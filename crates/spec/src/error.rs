use std::fmt;

/// One JSON Schema violation, located by JSON Pointer into the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaViolation {
    /// JSON Pointer to the offending value ("" is the document root).
    pub path: String,
    pub message: String,
}

impl fmt::Display for SchemaViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = if self.path.is_empty() {
            "/"
        } else {
            &self.path
        };
        write!(f, "{path}: {}", self.message)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("agent.yaml is not valid YAML: {0}")]
    Yaml(#[from] serde_yaml_ng::Error),

    #[error("agent.yaml does not match the schema:\n{}", list(.0))]
    Schema(Vec<SchemaViolation>),

    #[error("unknown profile '{name}' (defined: {})", if .defined.is_empty() { "none".to_string() } else { .defined.join(", ") })]
    UnknownProfile { name: String, defined: Vec<String> },

    #[error("invalid resolved spec: {0}")]
    Invalid(String),

    /// A choice for a new agent.yaml that cannot be used.
    #[error("{0}")]
    Choice(String),

    #[error("internal error: {0}")]
    Internal(String),
}

fn list(v: &[SchemaViolation]) -> String {
    v.iter()
        .map(|e| format!("  - {e}"))
        .collect::<Vec<_>>()
        .join("\n")
}
