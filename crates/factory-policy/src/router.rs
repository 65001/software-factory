use crate::config::{HostConfig, LimitsPolicy, PolicyConfig, parse_duration_str};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use factory_core::{
    Complexity, DataClass, Provider, Question, RoutePlan, RouteRequest, RouteResult, RouteRole,
    RoutingMode, RunnerCaps, RunnerId, UsageSnapshot,
};
use factory_traits::RoutingPolicy;
use std::time::Duration;

/// Pure deterministic Router implementing SPEC.md L151-L185.
pub struct CapacityRouter {
    pub routing_mode: RoutingMode,
    pub limits: LimitsPolicy,
    pub local_trivial_builder: Option<(RunnerId, u32)>,
    pub local_trivial_reviewer: Option<(RunnerId, u32)>,
    pub local_pii_planner: Option<(RunnerId, u32)>,
    pub local_pii_builder: Option<(RunnerId, u32)>,
    pub local_pii_reviewer: Option<(RunnerId, u32)>,
}

impl CapacityRouter {
    pub fn from_configs(host: &HostConfig, policy: &PolicyConfig) -> Self {
        let local_trivial_builder = host.local.trivial.as_ref().map(|t| {
            (
                RunnerId::new(format!("local:{}:{}", t.builder.endpoint, t.builder.model)),
                t.min_context,
            )
        });
        let local_trivial_reviewer = host.local.trivial.as_ref().map(|t| {
            (
                RunnerId::new(format!(
                    "local:{}:{}",
                    t.reviewer.endpoint, t.reviewer.model
                )),
                t.min_context,
            )
        });
        let local_pii_planner = host.local.pii.as_ref().map(|p| {
            (
                RunnerId::new(format!("local:{}:{}", p.planner.endpoint, p.planner.model)),
                p.min_context,
            )
        });
        let local_pii_builder = host.local.pii.as_ref().map(|p| {
            (
                RunnerId::new(format!("local:{}:{}", p.builder.endpoint, p.builder.model)),
                p.min_context,
            )
        });
        let local_pii_reviewer = host.local.pii.as_ref().map(|p| {
            (
                RunnerId::new(format!(
                    "local:{}:{}",
                    p.reviewer.endpoint, p.reviewer.model
                )),
                p.min_context,
            )
        });

        Self {
            routing_mode: policy.routing.policy,
            limits: policy.limits.clone(),
            local_trivial_builder,
            local_trivial_reviewer,
            local_pii_planner,
            local_pii_builder,
            local_pii_reviewer,
        }
    }

    /// Drops configured local roles whose runner isn't registered (no local harness
    /// yet, or the endpoint is down at startup). Trivial tasks then fall through to
    /// frontier runners instead of blocking; PiiData still blocks, because it may only
    /// run on `[local.pii]` models. Returns the dropped runner IDs.
    pub fn disable_unavailable_local_roles(&mut self, caps: &[RunnerCaps]) -> Vec<RunnerId> {
        let mut dropped = Vec::new();
        for slot in [
            &mut self.local_trivial_builder,
            &mut self.local_trivial_reviewer,
            &mut self.local_pii_planner,
            &mut self.local_pii_builder,
            &mut self.local_pii_reviewer,
        ] {
            if let Some((id, _)) = slot.as_ref() {
                if !caps.iter().any(|c| &c.runner_id == id) {
                    dropped.push(id.clone());
                    *slot = None;
                }
            }
        }
        dropped
    }

    fn compute_limit(
        &self,
        runner: &RunnerId,
        req: &RouteRequest,
        usage: &UsageSnapshot,
    ) -> Duration {
        let default_limit = match req.complexity {
            Complexity::Trivial => {
                parse_duration_str(&self.limits.trivial).unwrap_or(Duration::from_secs(10 * 60))
            }
            Complexity::Normal => {
                parse_duration_str(&self.limits.normal).unwrap_or(Duration::from_secs(45 * 60))
            }
        };
        if !self.limits.adaptive {
            return default_limit;
        }
        let floor = parse_duration_str(&self.limits.floor).unwrap_or(Duration::from_secs(5 * 60));
        let ceiling =
            parse_duration_str(&self.limits.ceiling).unwrap_or(Duration::from_secs(90 * 60));

        if let Some(&(p90_secs, samples)) =
            usage
                .p90_seconds
                .get(&(runner.clone(), req.task_class, req.complexity))
        {
            if samples >= 10 {
                let adapted = Duration::from_secs(((p90_secs as f64) * 1.5).round() as u64);
                return adapted.clamp(floor, ceiling);
            }
        }
        default_limit
    }

    fn capacity_score(&self, provider: Provider, usage: &UsageSnapshot) -> f32 {
        let Some(reading) = usage.readings.get(&provider) else {
            return 1.0;
        };
        match self.routing_mode {
            RoutingMode::MostCapacity => reading.remaining_fraction,
            RoutingMode::UseItOrLoseIt => {
                let hours_until_reset = reading
                    .resets_at
                    .map(|r| {
                        let secs = r.signed_duration_since(usage.now).num_seconds().max(60);
                        (secs as f32) / 3600.0
                    })
                    .unwrap_or(5.0);
                reading.remaining_fraction / hours_until_reset
            }
        }
    }

    fn is_cooling_down(&self, provider: Provider, usage: &UsageSnapshot) -> Option<DateTime<Utc>> {
        let reading = usage.readings.get(&provider)?;
        if !reading.cooling_down {
            return None;
        }
        let until = reading
            .resets_at
            .unwrap_or_else(|| usage.now + ChronoDuration::minutes(15));
        if until > usage.now { Some(until) } else { None }
    }

    fn pick_local_pinned(
        &self,
        target: Option<&(RunnerId, u32)>,
        req: &RouteRequest,
        usage: &UsageSnapshot,
        caps: &[RunnerCaps],
        missing_msg: &str,
    ) -> RouteResult {
        let Some((wanted_id, min_ctx)) = target else {
            return RouteResult::Block(Question {
                prompt: missing_msg.to_owned(),
                blocking: true,
            });
        };

        let Some(rc) = caps.iter().find(|c| &c.runner_id == wanted_id) else {
            return RouteResult::Block(Question {
                prompt: format!("configured local runner '{}' is not available", wanted_id),
                blocking: true,
            });
        };

        if rc.context_tokens.unwrap_or(0) < *min_ctx {
            return RouteResult::Block(Question {
                prompt: format!(
                    "local runner '{}' context ({:?}) is below min_context {}",
                    wanted_id, rc.context_tokens, min_ctx
                ),
                blocking: true,
            });
        }

        if let RouteRole::Reviewer { ref exclude, .. } = req.role {
            for ex_id in exclude {
                if let Some(ex_cap) = caps.iter().find(|c| &c.runner_id == ex_id) {
                    if !rc.is_independent_from(ex_cap) {
                        return RouteResult::Block(Question {
                            prompt: format!(
                                "local reviewer '{}' is not from a different model family than builder '{}'",
                                rc.runner_id, ex_cap.runner_id
                            ),
                            blocking: true,
                        });
                    }
                }
            }
        }

        RouteResult::Assigned(RoutePlan {
            runner_id: rc.runner_id.clone(),
            provider: rc.provider,
            wall_clock_limit: self.compute_limit(&rc.runner_id, req, usage),
            reason: "pinned local role".into(),
        })
    }
}

impl RoutingPolicy for CapacityRouter {
    fn route(&self, req: &RouteRequest, usage: &UsageSnapshot, caps: &[RunnerCaps]) -> RouteResult {
        // Hard rule 1: PiiData ALWAYS stays on [local.pii] models in every role.
        if req.data_class == DataClass::PiiData {
            let target = match req.role {
                RouteRole::Planner => self.local_pii_planner.as_ref(),
                RouteRole::Builder { .. } => self.local_pii_builder.as_ref(),
                RouteRole::Reviewer { .. } => self.local_pii_reviewer.as_ref(),
            };
            return self.pick_local_pinned(
                target,
                req,
                usage,
                caps,
                "PiiData work requires [local.pii] models configured in host factory.toml",
            );
        }

        // Hard rule 2: Trivial tasks use [local.trivial] if configured; otherwise fall through to frontier.
        if req.complexity == Complexity::Trivial {
            match req.role {
                RouteRole::Builder { .. } if self.local_trivial_builder.is_some() => {
                    return self.pick_local_pinned(
                        self.local_trivial_builder.as_ref(),
                        req,
                        usage,
                        caps,
                        "local trivial builder missing",
                    );
                }
                RouteRole::Reviewer { .. } if self.local_trivial_reviewer.is_some() => {
                    return self.pick_local_pinned(
                        self.local_trivial_reviewer.as_ref(),
                        req,
                        usage,
                        caps,
                        "local trivial reviewer missing",
                    );
                }
                _ => {}
            }
        }

        // Filter to frontier runners that support the language profile and optional repo allowlist.
        let eligible: Vec<&RunnerCaps> = caps
            .iter()
            .filter(|c| c.provider.is_frontier())
            .filter(|c| c.profiles.contains(&req.profile))
            .filter(|c| {
                req.allowed_runners
                    .as_ref()
                    .map(|list| list.contains(&c.runner_id))
                    .unwrap_or(true)
            })
            .collect();

        if eligible.is_empty() {
            return RouteResult::Block(Question {
                prompt: format!(
                    "no configured frontier runner supports profile {:?}",
                    req.profile
                ),
                blocking: true,
            });
        }

        // Apply role-specific exclusions.
        let role_filtered: Vec<&RunnerCaps> = match &req.role {
            RouteRole::Planner => eligible.clone(),
            RouteRole::Builder {
                attempt,
                previous_builder,
            } => {
                if *attempt >= 2 {
                    if let Some(prev_id) = previous_builder {
                        let others: Vec<&RunnerCaps> = eligible
                            .iter()
                            .copied()
                            .filter(|c| &c.runner_id != prev_id)
                            .filter(|c| self.is_cooling_down(c.provider, usage).is_none())
                            .collect();
                        if !others.is_empty() {
                            others
                        } else {
                            eligible.clone()
                        }
                    } else {
                        eligible.clone()
                    }
                } else {
                    eligible.clone()
                }
            }
            RouteRole::Reviewer {
                exclude,
                allow_fallback_overlap,
            } => {
                let excluded_caps: Vec<&RunnerCaps> = exclude
                    .iter()
                    .filter_map(|id| caps.iter().find(|c| &c.runner_id == id))
                    .collect();

                let strictly_independent: Vec<&RunnerCaps> = eligible
                    .iter()
                    .copied()
                    .filter(|cand| excluded_caps.iter().all(|ex| cand.is_independent_from(ex)))
                    .collect();

                if !strictly_independent.is_empty() {
                    strictly_independent
                } else if *allow_fallback_overlap {
                    // Feature-level review: exclude as many builders as possible.
                    let scored: Vec<(&RunnerCaps, usize)> = eligible
                        .iter()
                        .copied()
                        .map(|cand| {
                            let overlaps = excluded_caps
                                .iter()
                                .filter(|ex| !cand.is_independent_from(ex))
                                .count();
                            (cand, overlaps)
                        })
                        .collect();
                    let min_overlaps = scored.iter().map(|(_, o)| *o).min().unwrap_or(0);
                    scored
                        .into_iter()
                        .filter(|(_, o)| *o == min_overlaps)
                        .map(|(c, _)| c)
                        .collect()
                } else {
                    return RouteResult::Block(Question {
                        prompt: "no independent reviewer provider exists for this task".into(),
                        blocking: true,
                    });
                }
            }
        };

        // Separate available vs cooling-down candidates.
        let mut available: Vec<&RunnerCaps> = Vec::new();
        let mut earliest_reset: Option<DateTime<Utc>> = None;

        for cand in &role_filtered {
            if let Some(until) = self.is_cooling_down(cand.provider, usage) {
                earliest_reset = Some(match earliest_reset {
                    Some(prev) => prev.min(until),
                    None => until,
                });
            } else {
                available.push(*cand);
            }
        }

        if available.is_empty() {
            let until = earliest_reset.unwrap_or_else(|| usage.now + ChronoDuration::minutes(15));
            return RouteResult::Defer {
                until,
                reason: "all eligible providers are cooling down".into(),
            };
        }

        // Pick highest capacity score (deterministic tie-break by runner_id).
        available.sort_by(|a, b| {
            let sa = self.capacity_score(a.provider, usage);
            let sb = self.capacity_score(b.provider, usage);
            sb.total_cmp(&sa)
                .then_with(|| a.runner_id.cmp(&b.runner_id))
        });

        let chosen = available[0];
        let limit = self.compute_limit(&chosen.runner_id, req, usage);
        RouteResult::Assigned(RoutePlan {
            runner_id: chosen.runner_id.clone(),
            provider: chosen.provider,
            wall_clock_limit: limit,
            reason: format!(
                "capacity_score={:.3} mode={:?}",
                self.capacity_score(chosen.provider, usage),
                self.routing_mode
            ),
        })
    }
}
