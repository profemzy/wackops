//! What else a change affects.

use crate::ResourceRef;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AffectedObject {
    pub resource: ResourceRef,
    pub effect: String,
    /// It can stop working, or is deleted.
    pub is_loss: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlastRadius {
    /// Sentences about the change as a whole, such as how many Pods it stops.
    pub facts: Vec<String>,
    pub affected: Vec<AffectedObject>,
    /// Kinds that could not be read, so objects of them can be missing.
    pub unread: Vec<String>,
}
