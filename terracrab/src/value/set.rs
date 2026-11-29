use serde::{Deserialize, Serialize};

/// Elements of a known Terraform set. Like Go's `types.Set`, this keeps each
/// element until Terraform resolves its identity. In particular two unknowns
/// must not collapse into one just because their Rust values compare equal.
///
/// `Attr<Set<Attr<T>>>` can represent an unknown set, a known set of unknown
/// elements, and a known empty set.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Set<T>(Vec<T>);

impl<T> Set<T> {
    pub fn new(elements: Vec<T>) -> Self {
        Self(elements)
    }

    pub fn elements(&self) -> &[T] {
        &self.0
    }
}

impl<T> Default for Set<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: PartialEq> PartialEq for Set<T> {
    fn eq(&self, other: &Self) -> bool {
        super::equality::same_members(&self.0, &other.0, PartialEq::eq)
    }
}

impl<T: Eq> Eq for Set<T> {}
