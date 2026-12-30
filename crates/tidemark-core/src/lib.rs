//! The change event model every Tidemark source is normalised into.
//!
//! One schema across Kubernetes, `CloudTrail`, GitLab and the rest is what makes
//! cross-source timelines and correlation possible.

mod collector;
mod event;
mod incoming;
mod redact;

pub use collector::{Collector, commit_sha};
pub use event::{ChangeEvent, Kind, Risk, RiskOutOfRange, Source, Target};
pub use incoming::IncomingChange;
pub use redact::{CredentialInField, REDACTED, Redactor};
