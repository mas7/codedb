//! CodeDB v1 git-replay benchmark instrument (harness + gate evaluator).
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod agentic;
pub mod azure_editor;
pub mod baseline;
pub mod codedb_arm;
pub mod contract_gate;
pub mod contract_gate_real;
pub mod edit_stage;
pub mod gate;
pub mod gate_p6;
pub mod ground_truth;
pub mod impact;
pub mod impact_report;
pub mod longitudinal;
pub mod metrics;
pub mod replay;
pub mod report;
pub mod run;
pub mod served;
pub mod snapshot;
pub mod sweep_impact;
pub mod tokens;
pub mod types;
pub mod understand_gate;
