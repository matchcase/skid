//! Stable error codes (architecture.md §7).

use thiserror::Error;

#[derive(Debug, Error)]
pub enum SkidError {
    #[error("spec invalid: {0}")]
    SpecInvalid(String),
    #[error("duplicate placement for target {target} (from {first} and {second})")]
    DuplicatePlacement {
        target: String,
        first: String,
        second: String,
    },
    #[error("entry {name} has no recorded pin — run `skid update {name}`")]
    UnrecordedPin { name: String },
    #[error("fetch failed for {src}: {detail}")]
    FetchFailed { src: String, detail: String },
    #[error(
        "unset variable ${{{var}}} (resolved at materialize time from the process environment)"
    )]
    UnsetVar { var: String },
    #[error("no spec at {} — run `skid init`", .0.display())]
    NoSpec(std::path::PathBuf),
    #[error("no entry named {name} in the spec")]
    NoSuchEntry { name: String },
}
