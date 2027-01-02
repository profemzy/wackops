//! What else a change affects.

use crate::{AccessFacts, ResourceRef};
use serde::{Deserialize, Serialize};

/// Fields of an object that tell what a change does to other objects.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Relations {
    /// It is being deleted already.
    pub terminating: bool,
    /// Uid of the owner that keeps it in its state. Other owners only delete it with them.
    pub controller: Option<String>,
    pub rollout: Rollout,
    /// Up to this many replicas, a new Pod must be ready before an old one stops.
    pub new_first_up_to: i64,
    /// Number of the first Pod of a StatefulSet.
    pub first_ordinal: i64,
    /// Kind and name of the object that a HorizontalPodAutoscaler or a KEDA ScaledObject scales.
    pub scale_target: Option<(String, String)>,
    /// What a Pod, the Pod template of a workload or an Ingress uses.
    pub uses: Vec<Use>,
    pub access: Option<AccessFacts>,
}

/// How a workload replaces its Pods after a change of their template.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Rollout {
    #[default]
    Rolling,
    /// Stops all Pods before it starts new ones.
    Recreate,
    /// Only Pods from a certain number on.
    Partial,
    /// Someone has to delete the old Pods.
    OnDelete,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    pub kind: String,
    pub name: String,
    pub how: UseKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseKind {
    /// Environment values, which a container only reads when it starts.
    AtStart,
    Mounted,
    Other,
}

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
    /// Why the change may not work out.
    pub warnings: Vec<String>,
    pub affected: Vec<AffectedObject>,
    /// Kinds that could not be read, so objects of them can be missing.
    pub unread: Vec<String>,
    /// The only namespace that was read, or `None` for all of them.
    pub namespace: Option<String>,
}

/// A change to look at without asking the cluster for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SimulatedChange {
    Delete,
    Restart,
    ScaleToZero,
}
