use prometheus_client::encoding::text::encode;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;
use std::sync::Arc;

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct StageLabel {
    pub stage: String,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct ProviderLabel {
    pub provider: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct ReasonLabel {
    pub reason: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct CheckLabel {
    pub check: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RuleLabel {
    pub rule: String,
}

#[allow(dead_code)]
#[derive(Clone)]
pub struct FactoryMetrics {
    registry: Arc<Registry>,
    pub queue_depth: Family<StageLabel, Gauge>,
    pub sandbox_selftest_ok: Family<CheckLabel, Gauge>,
    pub circuit_breaker_trips: Family<ReasonLabel, Counter>,
    pub human_escalations: Family<ReasonLabel, Counter>,
    pub sensitive_hits: Family<RuleLabel, Counter>,
    pub pii_recheck_failures: Counter,
    pub keepawake_held: Gauge,
}

impl Default for FactoryMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl FactoryMetrics {
    pub fn new() -> Self {
        let mut registry = Registry::default();

        let queue_depth = Family::<StageLabel, Gauge>::default();
        registry.register(
            "factory_queue_depth",
            "How much work is waiting at each stage",
            queue_depth.clone(),
        );

        let sandbox_selftest_ok = Family::<CheckLabel, Gauge>::default();
        registry.register(
            "factory_sandbox_selftest_ok",
            "Whether each container sandbox boundary check passed (1=ok, 0=fail)",
            sandbox_selftest_ok.clone(),
        );

        let circuit_breaker_trips = Family::<ReasonLabel, Counter>::default();
        registry.register(
            "factory_circuit_breaker_trips",
            "How often run caps or quiet hours stop work",
            circuit_breaker_trips.clone(),
        );

        let human_escalations = Family::<ReasonLabel, Counter>::default();
        registry.register(
            "factory_human_escalations",
            "Why humans get paged",
            human_escalations.clone(),
        );

        let sensitive_hits = Family::<RuleLabel, Counter>::default();
        registry.register(
            "factory_sensitive_hits",
            "Which sensitive rules fire",
            sensitive_hits.clone(),
        );

        let pii_recheck_failures = Counter::default();
        registry.register(
            "factory_pii_recheck_failures",
            "Redaction misses caught before posting",
            pii_recheck_failures.clone(),
        );

        let keepawake_held = Gauge::default();
        registry.register(
            "factory_keepawake_held",
            "Whether the machine is being held awake (1=held, 0=released)",
            keepawake_held.clone(),
        );

        Self {
            registry: Arc::new(registry),
            queue_depth,
            sandbox_selftest_ok,
            circuit_breaker_trips,
            human_escalations,
            sensitive_hits,
            pii_recheck_failures,
            keepawake_held,
        }
    }

    pub fn render_prometheus(&self) -> String {
        let mut buf = String::new();
        let _ = encode(&mut buf, &self.registry);
        buf
    }
}
