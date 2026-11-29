//! Diagnostics are how a provider reports errors and warnings to the user.
//!
//! Almost every RPC response carries a `diagnostics` list. User facing problems (invalid config, API errors) belong
//! there, with an attribute path where possible so Terraform can point at the offending line. A gRPC `Status` error
//! is reserved for protocol/plugin bugs, Terraform shows those as a crashed provider.

use crate::proto::tfplugin6::diagnostic::Severity;
use crate::proto::tfplugin6::{AttributePath, Diagnostic};

mod path;
pub use path::{Indexed, Keyed, PathOf};

pub type Diagnostics = Vec<Diagnostic>;

impl Diagnostic {
    pub fn error(summary: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(Severity::Error, summary.into(), detail.into())
    }

    pub fn warning(summary: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(Severity::Warning, summary.into(), detail.into())
    }

    /// An error carrying the whole `eyre` chain as detail.
    pub fn from_report(summary: impl Into<String>, report: &eyre::Report) -> Self {
        Self::error(summary, format!("{report:#}"))
    }

    /// Points the diagnostic at an attribute, which Terraform shows as the source location.
    pub fn with_attribute(mut self, path: impl Into<AttributePath>) -> Self {
        self.attribute = Some(path.into());
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity() == Severity::Error
    }

    fn new(severity: Severity, summary: String, detail: String) -> Self {
        Self {
            severity: severity.into(),
            summary,
            detail,
            attribute: None,
        }
    }
}

impl From<Diagnostic> for Diagnostics {
    fn from(diagnostic: Diagnostic) -> Self {
        vec![diagnostic]
    }
}

pub fn has_errors(diagnostics: &[Diagnostic]) -> bool {
    diagnostics.iter().any(Diagnostic::is_error)
}
