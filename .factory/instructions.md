# software-factory Repository Conventions

- All gates, budgets, routing, and security checks live in deterministic Rust; never rely on LLMs for policy enforcement.
- Write at least one deterministic test named `inv_NNNN_*` for every invariant.
- Never write flaky tests or timing-sensitive sleeps in unit tests.
- Keep traits at every seam (`factory-traits`) so backends remain swappable.
