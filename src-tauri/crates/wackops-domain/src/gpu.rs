//! GPUs, what holds them and the AI services on them, as far as Kubernetes itself reports it.

use crate::{ErrorDetail, GitOpsOwner, HealthStatus, ResourceRef, UnreadSource};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Number of GPUs (or shares of one) for each Kubernetes resource name, such as `nvidia.com/gpu`.
pub type GpuCounts = BTreeMap<String, i64>;

/// Kubernetes keeps only the last time a Pod became ready. After this long, that is more likely a Pod
/// that was briefly not ready later on than a slow start.
pub const LONGEST_PLAUSIBLE_LOAD_SECONDS: i64 = 30 * 60;

/// What the GPU view needs from one object, next to its `ResourceSummary`.
#[derive(Debug, Clone, PartialEq)]
pub enum GpuFacts {
    Node {
        capacity: GpuCounts,
        allocatable: GpuCounts,
        /// Set if a DRA driver offers GPUs here. `capacity` and `allocatable` then count them too.
        devices: Option<NodeDevices>,
    },
    Pod(PodGpuFacts),
    Service {
        load_failure: Option<String>,
        /// What the service itself says about why it is not ready.
        not_ready_reason: Option<String>,
        /// It works on a change, so it does not say yet whether it is ready.
        is_undecided: bool,
    },
    /// What the Pods of a Deployment or StatefulSet will ask for.
    Template {
        requests: GpuCounts,
        /// As in `PodGpuFacts`.
        other_requests: GpuCounts,
        /// As in `PodGpuFacts`.
        is_selective: bool,
        server: Option<String>,
    },
    Scaler(ScalerFacts),
    Queue(QueueFacts),
    /// A Kueue LocalQueue, with the name of its ClusterQueue.
    LocalQueue(String),
    Queued(QueuedFacts),
    DeviceSlice(DeviceSlice),
    DeviceClaim(DeviceClaim),
    DeviceClass(DeviceClass),
    /// A DeviceClass that names the driver of other devices, such as network cards.
    OtherDeviceClass,
    DeviceTaint(DeviceTaint),
}

/// The GPUs that a DRA driver offers in one ResourceSlice. Dynamic Resource Allocation (DRA) gives
/// Pods certain devices, where a device plugin only counts them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceSlice {
    pub driver: String,
    pub pool: String,
    /// Slices of older generations no longer count.
    pub generation: i64,
    /// How many slices this generation of the pool has. Until all exist, it is not known what it offers.
    pub slice_count: usize,
    /// The node that the whole slice is for.
    pub node: Option<String>,
    /// What the devices of the pool can take from the GPUs that they are parts of.
    pub counters: Counters,
    pub devices: Vec<Device>,
}

/// Amounts by the name of a counter set and of a counter in it.
pub type Counters = BTreeMap<(String, String), i64>;

/// A GPU or a part of one. A driver can offer the same GPU as a whole and in parts.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub name: String,
    pub node: String,
    pub unit: GpuUnit,
    /// Size of a partition, such as `1g.10gb`.
    pub profile: Option<String>,
    /// Devices with the same value are on the same GPU. `None` for a partition of an unknown GPU.
    pub gpu: Option<String>,
    pub model: Option<String>,
    pub memory_mib: Option<i64>,
    pub driver_version: Option<String>,
    pub cuda_version: Option<String>,
    pub uses: Counters,
    /// What claims can take from a device that several of them can have at the same time.
    pub shared_capacity: BTreeMap<String, i64>,
    /// New Pods do not get it, unless they tolerate the taint.
    pub tainted: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceClaim {
    pub is_allocated: bool,
    /// Empty until the scheduler picked the devices.
    pub devices: Vec<ClaimedDevice>,
    pub asks: Vec<DeviceAsk>,
    /// Uids of the Pods that use the claim.
    pub pods: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaimedDevice {
    pub driver: String,
    pub pool: String,
    pub device: String,
    pub used_capacity: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceAsk {
    pub class: String,
    /// The request can also be met from these.
    pub other_classes: Vec<String>,
    pub count: i64,
    /// It has conditions of its own, next to the ones of its class.
    pub is_selective: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceClass {
    pub driver: String,
    pub picks: DevicePick,
    /// Pods that ask for this resource get a device of the class.
    pub extended_resource: Option<String>,
}

/// Which devices of its driver a DeviceClass stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevicePick {
    Any,
    WholeGpus,
    /// Its conditions say more, and WackOps does not evaluate them.
    Certain,
}

/// A DeviceTaintRule that keeps new Pods away. `None` stands for any.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceTaint {
    pub driver: Option<String>,
    pub pool: Option<String>,
    pub device: Option<String>,
}

/// The GPUs of a node that a DRA driver offers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeDevices {
    /// The driver may offer GPUs that are not counted, because its slices could not be read or the
    /// driver is still writing them.
    pub is_unknown: bool,
    /// A device plugin offers the same GPUs, so only the ones that claims hold are added.
    pub has_plugin: bool,
    /// A device plugin offered them before. Pods that got one from it keep it, without a claim.
    pub replaced_plugin: bool,
    /// How many of each resource claims hold. Pods can share a claim, so their requests can add up
    /// to more. `None` if the claims could not be read.
    pub held: Option<GpuCounts>,
    /// What a Pod gets for each resource that `held` counts.
    pub units: BTreeMap<String, GpuUnit>,
    pub gpu_count: Option<i64>,
    pub model: Option<String>,
    pub memory_mib: Option<i64>,
    pub driver_version: Option<String>,
    pub cuda_version: Option<String>,
}

/// A device that a Pod got through a ResourceClaim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldDevice {
    pub name: String,
    /// What it counts as in the requests of the Pod.
    pub resource: String,
    pub claim: String,
    /// Other Pods that use the same claim.
    pub other_pods: usize,
    /// It has a taint that keeps new Pods away.
    pub is_tainted: bool,
    /// The driver does not offer it any more, so it is missing in the numbers of the node.
    #[serde(skip)]
    pub is_gone: bool,
}

/// A ResourceClaim that a Pod uses.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimUse {
    pub name: String,
    /// Made for this Pod. Any other claim can be used by several Pods.
    pub is_own: bool,
    /// Kubernetes made the claim because the Pod asks for these resources.
    pub stands_for: Vec<String>,
}

/// What a KEDA ScaledObject does now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScalerState {
    Active,
    Idle,
    /// Someone stopped it on purpose.
    Paused,
    /// At least one trigger cannot be read, so it uses what is set for that case.
    Fallback,
    NotReady,
    Unknown,
}

/// The direction in which a scaler is paused. It still keeps the number of Pods within its limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScaleDirection {
    /// It removes no Pods.
    In,
    /// It adds no Pods.
    Out,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScalerFacts {
    pub min: i64,
    /// The number of Pods while no trigger is active, if it is another one than `min`.
    pub idle: Option<i64>,
    pub max: i64,
    pub state: ScalerState,
    /// The number of Pods that it keeps while it is paused, if someone set one.
    pub paused_at: Option<i64>,
    /// Not set if it is paused completely.
    pub paused_direction: Option<ScaleDirection>,
    /// Why it is not ready or only partly works, as KEDA reports it.
    pub problem: Option<String>,
    /// Types of its triggers, such as `prometheus`.
    pub triggers: Vec<String>,
}

impl ScalerFacts {
    /// Whether it accepts this number of Pods, and does not correct it even while it is paused in
    /// a direction.
    pub fn allows(&self, pods: i64) -> bool {
        match pods {
            0 => self.min == 0 || self.idle.is_some(),
            _ => (self.min..=self.max).contains(&pods),
        }
    }
}

/// How much of one GPU resource a Kueue ClusterQueue may give out, summed over its flavors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueQuota {
    pub resource: String,
    pub quota: Option<i64>,
    /// `None` until Kueue reports it.
    pub used: Option<i64>,
    /// The part of `used` that belongs to other queues of its cohort.
    pub borrowed: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueFacts {
    pub quotas: Vec<QueueQuota>,
    pub cohort: Option<String>,
    /// Of all its workloads, also ones without GPUs. `None` until Kueue reports it.
    pub waiting: Option<i64>,
    pub admitted: Option<i64>,
    /// Why it does not admit workloads, as Kueue reports it.
    pub problem: Option<String>,
}

/// A Kueue Workload that is not admitted yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedFacts {
    pub requests: GpuCounts,
    /// The LocalQueue.
    pub queue: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuQueue {
    pub target: ResourceRef,
    pub health: HealthStatus,
    pub status_label: String,
    #[serde(flatten)]
    pub facts: QueueFacts,
}

/// Something that waits in a queue before its Pods may start.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedWorkload {
    pub target: ResourceRef,
    /// What the workload stands for, such as `Job train`.
    pub owner: Option<String>,
    pub requests: GpuCounts,
    /// The LocalQueue.
    pub queue: Option<String>,
    /// The queue that `queue` leads to, if it is known.
    pub cluster_queue: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadScaler {
    pub target: ResourceRef,
    #[serde(flatten)]
    pub facts: ScalerFacts,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PodGpuFacts {
    pub requests: GpuCounts,
    /// Resources that can stand for GPUs, if a DeviceClass says so.
    pub other_requests: GpuCounts,
    pub claims: Vec<ClaimUse>,
    /// What of `requests` comes from each claim.
    pub claimed: BTreeMap<String, GpuCounts>,
    pub devices: Vec<HeldDevice>,
    /// It asks for devices with conditions that WackOps does not evaluate.
    pub is_selective: bool,
    /// The Pod ended, so it no longer holds its GPUs.
    pub finished: bool,
    /// What the Pod itself reports. Its containers can still look ready after their node died.
    pub ready: bool,
    pub runtime_class: Option<String>,
    /// Name of the AI server that the Pod runs, such as vLLM.
    pub server: Option<String>,
    pub start: Vec<StartStep>,
    /// Why the scheduler has not placed the Pod yet.
    pub unscheduled_reason: Option<String>,
    /// Something such as a queue keeps the scheduler from placing the Pod on purpose.
    pub held_back: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartStepKind {
    ModelFiles,
    /// From the start of the main container until the Pod is ready.
    Load,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartStepState {
    Waiting,
    Running,
    Done,
    Failed,
    /// The Pod was ready since this container started, and then stopped being ready.
    LostReady,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartStep {
    pub kind: StartStepKind,
    /// The container that does this step.
    pub container: String,
    pub state: StartStepState,
    pub seconds: Option<i64>,
    /// How the container ended. If it runs again, how it ended before.
    pub exit_code: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GpuSharing {
    Exclusive,
    TimeSlicing,
    Mps,
    Mig,
}

/// What a Pod gets when it asks for one of a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GpuUnit {
    Gpu,
    /// Use of a GPU together with other Pods.
    Share,
    /// A part of a GPU with its own memory.
    Partition,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuSlots {
    pub resource: String,
    pub unit: GpuUnit,
    pub capacity: i64,
    pub allocatable: i64,
    /// `None` if not all Pods or ResourceClaims could be read.
    pub requested: Option<i64>,
    /// A DRA driver offers them, and not a device plugin.
    pub is_device: bool,
}

/// A Pod that holds GPUs or waits for them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuPod {
    pub target: ResourceRef,
    /// The AI service that the Pod belongs to.
    pub service: Option<String>,
    pub gpus: i64,
    pub requests: GpuCounts,
    /// How many of `gpus` come from each ResourceClaim. Pods in a namespace can share a claim.
    pub claims: BTreeMap<String, i64>,
    /// Only known if the Pod got them through DRA.
    pub devices: Vec<HeldDevice>,
    pub ready: bool,
    pub health: HealthStatus,
    pub status_label: String,
    pub unscheduled_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuPlatformPod {
    pub role: String,
    pub target: ResourceRef,
    pub health: HealthStatus,
    pub status_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuNode {
    pub target: ResourceRef,
    pub health: HealthStatus,
    pub status_label: String,
    /// Whether the scheduler can place new Pods here.
    pub accepts_pods: bool,
    pub model: Option<String>,
    pub family: Option<String>,
    /// Memory of one GPU.
    pub memory_mib: Option<i64>,
    pub driver_version: Option<String>,
    pub cuda_version: Option<String>,
    /// Physical GPUs, if known. The slots can be more if Pods share GPUs.
    pub gpu_count: Option<i64>,
    pub sharing: Option<GpuSharing>,
    /// A DRA driver may offer GPUs here that WackOps does not know.
    pub devices_unknown: bool,
    pub slots: Vec<GpuSlots>,
    pub pods: Vec<GpuPod>,
    pub platform: Vec<GpuPlatformPod>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuTotals {
    pub allocatable: i64,
    /// `None` if not all Pods could be read.
    pub requested: Option<i64>,
    /// The most whole GPUs that are free on one node, because a Pod cannot use GPUs of two nodes.
    pub largest_free: Option<i64>,
    /// Free shares and partitions. More than one rarely helps a Pod, and is often refused.
    pub free_shares: Option<i64>,
}

/// What a Pod that waits for a GPU competes for.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuClusterUse {
    /// `None` if the nodes could not be read.
    pub totals: Option<GpuTotals>,
    /// Pods without a node that ask for GPUs. `None` if not all Pods could be read.
    pub waiting: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadPods {
    pub total: usize,
    pub ready: usize,
    pub gpus: i64,
    pub nodes: Vec<String>,
    pub runtime_class: Option<String>,
    /// Start of the Pod that is furthest from ready.
    pub start: Vec<StartStep>,
}

/// An AI service, a Pod without one that uses GPUs or runs an AI server, or a Deployment or
/// StatefulSet for such Pods that KEDA scaled to 0.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuWorkload {
    pub target: ResourceRef,
    pub health: HealthStatus,
    pub status_label: String,
    pub server: Option<String>,
    pub load_failure: Option<String>,
    pub gitops_owner: Option<GitOpsOwner>,
    /// The KEDA object that sets its number of Pods.
    pub scaler: Option<WorkloadScaler>,
    /// `None` if the Pods could not be read.
    pub pods: Option<WorkloadPods>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuOverview {
    /// `None` if the nodes could not be read.
    pub totals: Option<GpuTotals>,
    pub nodes: Vec<GpuNode>,
    pub waiting: Vec<GpuPod>,
    pub workloads: Vec<GpuWorkload>,
    /// Kueue ClusterQueues with a quota for GPUs.
    pub queues: Vec<GpuQueue>,
    /// What waits in a queue and asks for GPUs, without Pods that already are in `waiting`.
    pub queued: Vec<QueuedWorkload>,
    /// Whether the Pods of all namespaces could be read.
    pub pods_complete: bool,
    /// Whether every kind of AI service that the cluster has could be read.
    pub services_complete: bool,
    pub unread: Vec<UnreadSource>,
}

/// A Pod that uses GPUs or runs an AI server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuPodDetails {
    pub pod: GpuPod,
    pub server: Option<String>,
    pub runtime_class: Option<String>,
    pub start: Vec<StartStep>,
}

/// What the details of one Node or Pod show about GPUs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuDetails {
    /// The node itself, or the one that the Pod runs on. For a Pod, who else uses it is not read.
    pub node: Option<GpuNode>,
    pub pod: Option<GpuPodDetails>,
    pub unread: Vec<UnreadSource>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingGpuPods {
    pub pods: usize,
    pub gpus: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiServiceCount {
    pub total: usize,
    pub ready: usize,
}

/// What Home shows about GPUs and AI services.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuSummary {
    /// `None` if the nodes could not be read.
    pub totals: Option<GpuTotals>,
    pub gpu_nodes: usize,
    /// What Pods get on these nodes, each kind once.
    pub units: Vec<GpuUnit>,
    /// GPU Pods in scope that have no node. `None` if the Pods could not be read.
    pub waiting: Option<WaitingGpuPods>,
    /// AI services in scope. `None` if not every kind of them could be read.
    pub services: Option<AiServiceCount>,
}

/// A part of a GPU with its own memory (MIG). Temperature and power exist only for the whole GPU.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuPartition {
    pub id: String,
    pub name: String,
    pub memory_used_mib: Option<i64>,
    pub memory_total_mib: Option<i64>,
    pub load_percent: Option<i64>,
    pub pods: Vec<String>,
}

/// What the exporter on a node reports about one GPU right now. `None` stands for a value that it
/// does not report.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuReading {
    pub id: String,
    pub name: String,
    pub memory_used_mib: Option<i64>,
    pub memory_total_mib: Option<i64>,
    pub load_percent: Option<i64>,
    pub temperature_celsius: Option<i64>,
    pub power_watts: Option<i64>,
    /// The GPU could not replace a broken part of its memory with a spare one.
    pub repair_failed: bool,
    /// Code of the last error that the driver reported (XID). It stays after the problem is over.
    pub last_error_code: Option<i64>,
    /// Pods on this GPU, as `namespace/name`.
    pub pods: Vec<String>,
    pub partitions: Vec<GpuPartition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuNodeReadings {
    pub node: String,
    /// The Pod that reports them, as `namespace/name`.
    pub exporter: String,
    pub gpus: Vec<GpuReading>,
    /// Why the GPUs of this node could not be read.
    pub error: Option<ErrorDetail>,
}

/// Live readings of the nodes that run an exporter.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuLive {
    /// Whether the user turned this on for the cluster. If not, nothing is read.
    pub enabled: bool,
    pub nodes: Vec<GpuNodeReadings>,
}

/// A custom resource that stands for an AI service, and how to recognize its Pods.
pub struct AiServiceKind {
    pub group: &'static str,
    pub kind: &'static str,
    /// Label whose value is the name of the service.
    pub name_label: &'static str,
    /// Label that must also match if the name label is a common one.
    pub marker: Option<(&'static str, &'static str)>,
}

pub const AI_SERVICE_KINDS: [AiServiceKind; 4] = [
    AiServiceKind {
        group: "serving.kserve.io",
        kind: "InferenceService",
        name_label: "serving.kserve.io/inferenceservice",
        marker: None,
    },
    AiServiceKind {
        group: "serving.kserve.io",
        kind: "LLMInferenceService",
        name_label: "app.kubernetes.io/name",
        marker: Some(("app.kubernetes.io/part-of", "llminferenceservice")),
    },
    AiServiceKind {
        group: "apps.nvidia.com",
        kind: "NIMService",
        name_label: "app.kubernetes.io/name",
        marker: Some(("app.kubernetes.io/managed-by", "k8s-nim-operator")),
    },
    AiServiceKind {
        group: "ray.io",
        kind: "RayCluster",
        name_label: "ray.io/cluster",
        marker: None,
    },
];
