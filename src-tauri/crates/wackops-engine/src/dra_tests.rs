//! What WackOps shows for the objects that DRA drivers publish, from their JSON to the page.

use serde_json::{Value, json};
use wackops_domain::{ContextId, GpuFacts, GpuNode, GpuOverview, ResourceSummary};
use wackops_graph::{
    Change, DeviceGaps, PodsRead, Template, add_devices, add_gpu_incidents, build_gpu_overview,
    claims_gpus, gpu_need, gpu_summary, gpu_warning,
};
use wackops_kube::projection::project_dynamic_object;

const NVIDIA: &str = "gpu.nvidia.com";
const AMD: &str = "gpu.amd.com";

fn object(kind: &str, name: &str, mut data: Value) -> ResourceSummary {
    let (version, plural) = match kind {
        "Node" => ("v1", "nodes"),
        "Pod" => ("v1", "pods"),
        _ => ("resource.k8s.io/v1", ""),
    };
    let namespace = matches!(kind, "Pod" | "ResourceClaim").then_some("ai");
    data["apiVersion"] = json!(version);
    data["kind"] = json!(kind);
    data["metadata"] = json!({ "name": name, "namespace": namespace, "uid": name });
    let object = serde_json::from_value(data).unwrap();
    project_dynamic_object(&ContextId::new("c"), version, kind, plural, &object)
}

fn slice(name: &str, driver: &str, of_pool: (i64, usize), spec: Value) -> ResourceSummary {
    let pool = json!({ "name": "n", "generation": of_pool.0, "resourceSliceCount": of_pool.1 });
    let mut all = json!({ "driver": driver, "nodeName": "n", "pool": pool });
    all.as_object_mut()
        .unwrap()
        .extend(spec.as_object().unwrap().clone());
    object("ResourceSlice", name, json!({ "spec": all }))
}

fn gpu(index: usize) -> Value {
    json!({ "name": format!("gpu-{index}"), "attributes": { "type": { "string": "gpu" } }, "capacity": { "memory": { "value": "80Gi" } } })
}

fn with(mut base: Value, changes: Value) -> Value {
    let changes = changes.as_object().unwrap().clone();
    base.as_object_mut().unwrap().extend(changes);
    base
}

fn tainted(device: Value) -> Value {
    with(
        device,
        json!({ "taints": [{ "key": "gpu.nvidia.com/xid", "value": "79", "effect": "NoSchedule" }] }),
    )
}

/// Whole GPUs of NVIDIA, and the class that the chart of its driver makes.
fn nvidia(gpus: Vec<Value>) -> Vec<ResourceSummary> {
    vec![
        slice("s", NVIDIA, (1, 1), json!({ "devices": gpus })),
        nvidia_class(json!("nvidia.com/gpu")),
    ]
}

fn nvidia_class(resource: Value) -> ResourceSummary {
    let condition =
        "device.driver == 'gpu.nvidia.com' && device.attributes['gpu.nvidia.com'].type == 'gpu'";
    class(NVIDIA, condition, resource)
}

fn class(name: &str, condition: &str, resource: Value) -> ResourceSummary {
    object(
        "DeviceClass",
        name,
        json!({ "spec": { "extendedResourceName": resource, "selectors": [{ "cel": { "expression": condition } }] } }),
    )
}

fn request(changes: Value) -> Value {
    let exactly = with(json!({ "deviceClassName": NVIDIA, "count": 1 }), changes);
    json!([{ "name": "gpu", "exactly": exactly }])
}

/// A claim that has these devices, or waits for them.
fn claim(name: &str, driver: &str, devices: &[&str], requests: Value) -> ResourceSummary {
    let results = devices.iter().map(|d| json!({ "driver": driver, "pool": "n", "device": d, "request": "gpu", "consumedCapacity": { "memory": "20Gi" } }));
    let results: Vec<_> = results.collect();
    let status = match results.is_empty() {
        true => json!({}),
        false => json!({ "allocation": { "devices": { "results": results } } }),
    };
    object(
        "ResourceClaim",
        name,
        json!({ "spec": { "devices": { "requests": requests } }, "status": status }),
    )
}

fn node(gpus_of_plugin: Value) -> ResourceSummary {
    object(
        "Node",
        "n",
        json!({ "status": { "capacity": gpus_of_plugin, "allocatable": gpus_of_plugin, "conditions": [{ "type": "Ready", "status": "True" }] } }),
    )
}

fn pod(name: &str, is_running: bool, claims: &[&str], limits: Value) -> ResourceSummary {
    let claims: Vec<_> = claims
        .iter()
        .map(|c| json!({ "name": c, "resourceClaimName": c }))
        .collect();
    let status = match is_running {
        true => {
            json!({ "phase": "Running", "conditions": [{ "type": "Ready", "status": "True" }] })
        }
        false => {
            json!({ "phase": "Pending", "conditions": [{ "type": "PodScheduled", "status": "False", "reason": "Unschedulable", "message": "0/1 nodes are available" }] })
        }
    };
    object(
        "Pod",
        name,
        json!({
            "spec": { "nodeName": is_running.then_some("n"), "resourceClaims": claims, "containers": [{ "name": "main", "image": "app", "resources": { "limits": limits } }] },
            "status": status
        }),
    )
}

struct Shown {
    overview: GpuOverview,
    incidents: Vec<String>,
    waiting_gpus: i64,
}

impl Shown {
    fn node(&self) -> &GpuNode {
        &self.overview.nodes[0]
    }

    /// Resource, capacity, held and free of each kind of GPU.
    fn slots(&self) -> Vec<(&str, i64, Option<i64>, Option<i64>)> {
        let slots = self.node().slots.iter();
        slots
            .map(|s| {
                (
                    s.resource.as_str(),
                    s.capacity,
                    s.requested,
                    s.requested.map(|r| s.allocatable - r),
                )
            })
            .collect()
    }

    fn blocked(&self) -> &str {
        let found = self
            .incidents
            .iter()
            .find(|i| i.starts_with("No node for GPU Pod"));
        found.expect("a Pod waits")
    }
}

fn show_node(
    node: ResourceSummary,
    mut pods: Vec<ResourceSummary>,
    objects: &[ResourceSummary],
    gaps: DeviceGaps,
) -> Shown {
    let mut nodes = [node];
    add_devices(&mut nodes, &mut pods, objects, gaps);
    let read = PodsRead::AllNamespaces(&pods);
    let incidents = add_gpu_incidents(Vec::new(), Some(&nodes), read, &[], &[]);
    let summary = gpu_summary(Some(&nodes), read, &[], true);
    Shown {
        overview: build_gpu_overview(Some(&nodes), read, &[], |_| true),
        incidents: incidents
            .iter()
            .map(|f| format!("{}: {}", f.title, f.summary))
            .collect(),
        waiting_gpus: summary.and_then(|s| s.waiting).map_or(0, |w| w.gpus),
    }
}

fn show(pods: Vec<ResourceSummary>, objects: &[ResourceSummary]) -> Shown {
    show_node(node(json!({})), pods, objects, DeviceGaps::default())
}

fn one_gpu() -> Value {
    json!({ "nvidia.com/gpu": "1" })
}

#[test]
fn a_plugin_and_a_driver_on_one_node_offer_the_same_gpus() {
    let mut objects = nvidia((0..8).map(gpu).collect());
    objects.push(claim("c", NVIDIA, &["gpu-7"], request(json!({}))));
    let pods = vec![
        pod("plugin", true, &[], json!({ "nvidia.com/gpu": "4" })),
        pod("claims", true, &["c"], json!({})),
    ];
    let plugin = node(json!({ "nvidia.com/gpu": "8" }));
    let shown = show_node(plugin, pods, &objects, DeviceGaps::default());
    assert_eq!(shown.slots(), [("nvidia.com/gpu", 8, Some(5), Some(3))]);
    assert!(!shown.node().slots[0].is_device);
}

#[test]
fn a_plugin_and_a_driver_with_another_name_do_not_add_up() {
    let mut objects = nvidia(vec![gpu(0), gpu(1)]);
    objects[1] = nvidia_class(Value::Null);
    let plugin = node(json!({ "nvidia.com/gpu": "2" }));
    let shown = show_node(plugin, vec![], &objects, DeviceGaps::default());
    assert_eq!(shown.slots(), [("nvidia.com/gpu", 2, Some(0), Some(2))]);
}

#[test]
fn a_running_pod_holds_only_what_its_claim_has() {
    let mut objects = nvidia(vec![gpu(0)]);
    objects.push(claim("c", NVIDIA, &[], request(json!({}))));
    let shown = show(vec![pod("p", true, &["c"], json!({}))], &objects);
    assert_eq!(shown.slots(), [("nvidia.com/gpu", 1, Some(0), Some(1))]);
    assert!(shown.node().pods.is_empty());
}

#[test]
fn a_tainted_gpu_in_use_hides_no_free_one() {
    let mut objects = nvidia(vec![tainted(gpu(0)), gpu(1)]);
    objects.push(claim("c", NVIDIA, &["gpu-0"], request(json!({}))));
    let pods = vec![
        pod("old", true, &["c"], json!({})),
        pod("new", false, &[], one_gpu()),
    ];
    let shown = show(pods, &objects);
    assert_eq!(shown.slots(), [("nvidia.com/gpu", 2, Some(1), Some(1))]);
    let found = shown.incidents.iter().find(|i| i.contains("have a taint"));
    assert!(found.unwrap().starts_with("Node n has GPUs in use"));
    assert!(shown.node().pods[0].devices[0].is_tainted);
    assert!(
        shown.blocked().contains("Enough GPUs are free"),
        "{}",
        shown.blocked()
    );
}

/// The modes of one GPU exclude each other with a counter of 1, and it is shared in all but `spx`.
fn amd_modes(memory_mode_in_use: Option<&str>) -> Vec<ResourceSummary> {
    let modes = [
        ("spx", "nps1", 1),
        ("dpx", "nps1", 2),
        ("qpx", "nps1", 4),
        ("cpx", "nps1", 8),
        ("cpx", "nps4", 8),
    ];
    let devices = modes.iter().map(|(compute, memory, parts)| {
        let kind = if *parts == 1 { "amdgpu" } else { "amdgpu-partition" };
        let mut device = json!({
            "name": format!("gpu-0-{compute}-{memory}"),
            "attributes": { "type": { "string": kind }, "partitionProfile": { "string": format!("{compute}_{memory}") } },
            "capacity": { "partitions": { "value": parts.to_string() }, "memory": { "value": "192Gi" } },
            "consumesCounters": [{ "counterSet": "gpu-0", "counters": { "mode": { "value": "1" } } }]
        });
        device["allowMultipleAllocations"] = json!(*parts > 1);
        if memory_mode_in_use.is_some_and(|used| used != *memory) {
            device["taints"] = json!([{ "key": "amd.com/memory", "effect": "NoExecute" }]);
        }
        device
    });
    let counters = json!([{ "name": "gpu-0", "counters": { "mode": { "value": "1" } } }]);
    vec![
        slice(
            "devices",
            AMD,
            (1, 2),
            json!({ "devices": devices.collect::<Vec<_>>() }),
        ),
        slice(
            "counters",
            AMD,
            (1, 2),
            json!({ "sharedCounters": counters }),
        ),
        class(AMD, "device.driver == 'gpu.amd.com'", json!("amd.com/gpu")),
    ]
}

#[test]
fn one_gpu_of_amd_counts_once_in_every_mode() {
    assert_eq!(
        show(vec![], &amd_modes(None)).slots(),
        [("amd.com/gpu", 1, Some(0), Some(1))]
    );
    for (device, resource, free) in [
        ("gpu-0-spx-nps1", "amd.com/gpu", 0),
        ("gpu-0-cpx-nps1", "gpu.amd.com/cpx_nps1.shared", 1),
    ] {
        let mut objects = amd_modes(Some("nps1"));
        objects.push(claim("c", AMD, &[device], request(json!({}))));
        let shown = show(vec![pod("p", true, &["c"], json!({}))], &objects);
        assert_eq!(shown.slots(), [(resource, 1 + free, Some(1), Some(free))]);
        // The driver taints the modes that are locked out, which is no fault
        assert!(shown.incidents.is_empty(), "{:?}", shown.incidents);
    }
}

#[test]
fn a_gpu_that_virtual_machines_can_use_too_counts_once() {
    let address = json!({ "string": "0000:01:00.0" });
    let listed = |name: &str, kind: &str| json!({ "name": name, "attributes": { "type": { "string": kind }, "resource.kubernetes.io/pciBusID": address } });
    let shown = show(
        vec![],
        &nvidia(vec![listed("gpu-0", "gpu"), listed("gpu-vfio-0", "vfio")]),
    );
    assert_eq!(shown.slots(), [("nvidia.com/gpu", 1, Some(0), Some(1))]);
    assert_eq!(shown.node().gpu_count, Some(1));
}

#[test]
fn a_shared_gpu_has_room_although_an_engine_does_not_exist() {
    let shared = with(
        gpu(0),
        json!({ "allowMultipleAllocations": true, "capacity": { "memory": { "value": "40Gi" }, "encoders": { "value": "0" } } }),
    );
    for (claims, free) in [(0, 1), (1, 1), (2, 0)] {
        let mut objects = nvidia(vec![shared.clone()]);
        objects.extend(
            (0..claims).map(|i| claim(&format!("c{i}"), NVIDIA, &["gpu-0"], request(json!({})))),
        );
        let slots = show(vec![], &objects);
        let expected = (
            "gpu.nvidia.com/gpu.shared",
            claims + free,
            Some(claims),
            Some(free),
        );
        assert_eq!(slots.slots(), [expected]);
    }
}

#[test]
fn half_of_an_update_of_a_driver_says_nothing() {
    let objects = vec![
        slice(
            "old",
            NVIDIA,
            (1, 1),
            json!({ "devices": (0..4).map(gpu).collect::<Vec<_>>() }),
        ),
        slice("new", NVIDIA, (2, 4), json!({ "devices": [gpu(0)] })),
        nvidia_class(json!("nvidia.com/gpu")),
    ];
    let shown = show(vec![pod("p", false, &[], one_gpu())], &objects);
    assert!(shown.overview.totals.is_none());
    assert!(shown.node().devices_unknown && shown.node().slots.is_empty());
    assert!(
        shown.blocked().contains("just updating its list of GPUs"),
        "{}",
        shown.blocked()
    );
}

#[test]
fn a_pod_learns_why_it_waits_only_where_that_is_certain() {
    let unclear = "WackOps does not check which devices match";
    let shared = with(gpu(0), json!({ "allowMultipleAllocations": true }));
    let cases = [
        // A plain request
        (vec![gpu(0)], one_gpu(), Value::Null, "Enough GPUs are free"),
        (
            vec![],
            json!({ "nvidia.com/gpu": "1" }),
            Value::Null,
            "No node reports a usable",
        ),
        (
            vec![tainted(gpu(0))],
            json!({}),
            request(json!({})),
            "No node reports a usable nvidia.com/gpu",
        ),
        (
            vec![gpu(0)],
            json!({}),
            request(json!({ "count": 2 })),
            "No node has more than 1",
        ),
        // The names that every class has, and one that no node reports
        (
            vec![gpu(0)],
            json!({ "deviceclass.resource.kubernetes.io/gpu.nvidia.com": "2" }),
            Value::Null,
            "No node has more than 1 x nvidia.com/gpu",
        ),
        (
            vec![gpu(0)],
            json!({ "example.com/fast": "1" }),
            Value::Null,
            unclear,
        ),
        // Requests with conditions
        (vec![shared], one_gpu(), Value::Null, unclear),
        (
            vec![tainted(gpu(0))],
            json!({}),
            request(json!({ "tolerations": [{ "operator": "Exists" }] })),
            unclear,
        ),
        (
            vec![gpu(0)],
            json!({}),
            request(json!({ "selectors": [{ "cel": { "expression": "true" } }] })),
            unclear,
        ),
        (
            vec![gpu(0)],
            json!({}),
            request(json!({ "allocationMode": "All" })),
            unclear,
        ),
        (
            vec![gpu(0)],
            json!({}),
            json!([{ "name": "gpu", "firstAvailable": [{ "name": "two", "deviceClassName": NVIDIA, "count": 2 }, { "name": "one", "deviceClassName": NVIDIA }] }]),
            unclear,
        ),
    ];
    for (gpus, limits, requests, expected) in cases {
        let mut objects = nvidia(gpus);
        objects.push(class(
            "fast",
            "device.driver == 'gpu.nvidia.com' && device.attributes['gpu.nvidia.com'].memory > 1",
            json!("example.com/fast"),
        ));
        let uses_claim = !requests.is_null();
        if uses_claim {
            objects.push(claim("c", NVIDIA, &[], requests.clone()));
        }
        let claims: &[&str] = if uses_claim { &["c"] } else { &[] };
        let shown = show(vec![pod("p", false, claims, limits.clone())], &objects);
        assert!(
            shown.blocked().contains(expected),
            "{limits} {requests}: {}",
            shown.blocked()
        );
    }
}

#[test]
fn pods_with_one_claim_wait_for_one_gpu() {
    let mut objects = nvidia(vec![gpu(0)]);
    objects.push(claim("c", NVIDIA, &[], request(json!({}))));
    let pods = ["a", "b"].map(|name| pod(name, false, &["c"], json!({})));
    assert_eq!(show(pods.into(), &objects).waiting_gpus, 1);
}

#[test]
fn a_pod_whose_claim_has_a_gpu_waits_for_something_else() {
    let mut objects = nvidia(vec![gpu(0)]);
    objects.push(claim("c", NVIDIA, &["gpu-0"], request(json!({}))));
    let pods = vec![
        pod("a", true, &["c"], json!({})),
        pod("b", false, &["c"], json!({})),
    ];
    let shown = show(pods, &objects);
    assert!(
        shown
            .blocked()
            .contains("ResourceClaim c already has its GPUs"),
        "{}",
        shown.blocked()
    );
}

#[test]
fn every_node_has_its_own_gpu_0() {
    let other = with(
        json!({ "driver": NVIDIA, "nodeName": "earlier", "pool": { "name": "earlier", "generation": 1, "resourceSliceCount": 1 } }),
        json!({ "devices": [with(gpu(0), json!({ "allowMultipleAllocations": true }))] }),
    );
    let mut objects = vec![object("ResourceSlice", "a", json!({ "spec": other }))];
    objects.extend(nvidia(vec![gpu(0)]));
    objects.push(claim("c", NVIDIA, &["gpu-0"], request(json!({}))));
    let shown = show(vec![pod("p", true, &["c"], json!({}))], &objects);
    assert_eq!(shown.slots(), [("nvidia.com/gpu", 1, Some(1), Some(0))]);
}

#[test]
fn gpus_that_are_gone_stay_with_the_pods_that_share_them() {
    let objects = [
        nvidia_class(json!("nvidia.com/gpu")),
        claim("c", NVIDIA, &["gpu-0"], request(json!({}))),
    ];
    let pods = ["a", "b"].map(|name| pod(name, true, &["c"], json!({})));
    let shown = show(pods.into(), &objects);
    assert_eq!(shown.slots(), [("nvidia.com/gpu", 0, Some(1), Some(-1))]);
}

#[test]
fn absurd_numbers_do_not_overflow() {
    let mut objects = nvidia(vec![gpu(0)]);
    let huge = json!([{ "name": "a", "exactly": { "deviceClassName": NVIDIA, "count": i64::MAX } }, { "name": "b", "exactly": { "deviceClassName": NVIDIA } }]);
    objects.push(claim("c", NVIDIA, &[], huge));
    let shown = show(vec![pod("p", false, &["c"], json!({}))], &objects);
    assert!(shown.blocked().contains("No node has more than 1"));
}

/// What the preview says if a Deployment without Pods starts one that asks for this.
fn first_pod(limits: Value, pods: Vec<ResourceSummary>, objects: &[ResourceSummary]) -> String {
    first_pod_on(node(json!({})), limits, pods, objects)
}

fn first_pod_on(
    node: ResourceSummary,
    limits: Value,
    mut pods: Vec<ResourceSummary>,
    objects: &[ResourceSummary],
) -> String {
    let mut nodes = [node];
    let spec = json!({ "containers": [{ "name": "main", "image": "app", "resources": { "limits": limits } }] });
    let data = json!({ "apiVersion": "apps/v1", "kind": "Deployment", "metadata": { "name": "api", "namespace": "ai", "uid": "api" }, "spec": { "replicas": 0, "template": { "spec": spec } } });
    let data = serde_json::from_value(data).unwrap();
    let context = ContextId::new("c");
    let mut all = [project_dynamic_object(
        &context,
        "apps/v1",
        "Deployment",
        "deployments",
        &data,
    )];
    let gaps = DeviceGaps::default();
    add_devices(&mut nodes, &mut pods, objects, gaps);
    add_devices(&mut [], &mut all, objects, gaps);
    let change = Change::Pods {
        scale_to: Some(1),
        template: Template::Same,
    };
    let need = gpu_need(&all[0].resource_ref, change, &all).unwrap();
    gpu_warning(&need, Some(&nodes), Some(&pods), &[]).unwrap_or_default()
}

#[test]
fn the_first_pod_of_a_workload_may_match_a_free_device() {
    let condition = "device.driver == 'gpu.nvidia.com' && device.attributes['gpu.nvidia.com'].profile == '1g.5gb'";
    let mut objects = nvidia(vec![gpu(0)]);
    objects.push(class("mig", condition, json!("nvidia.com/mig-1g.5gb")));
    objects.push(class("big", condition, json!("example.com/h100")));
    for resource in ["nvidia.com/mig-1g.5gb", "example.com/h100"] {
        let warning = first_pod(json!({ resource: "1" }), vec![], &objects);
        assert!(
            warning.contains("does not check which free devices match"),
            "{warning}"
        );
    }
    assert_eq!(first_pod(one_gpu(), vec![], &objects), "");
    let two = first_pod(json!({ "nvidia.com/gpu": "2" }), vec![], &objects);
    assert!(two.contains("has to wait"), "{two}");
}

#[test]
fn a_gpu_that_is_gone_takes_no_other_one() {
    let mut objects = nvidia(vec![gpu(0)]);
    objects.push(claim("c", NVIDIA, &["gpu-9"], request(json!({}))));
    let pods = ["a", "b"].map(|name| pod(name, true, &["c"], json!({})));
    assert_eq!(first_pod(one_gpu(), pods.to_vec(), &objects), "");
    // The number of a plugin does include it
    let plugin = node(one_gpu());
    let warning = first_pod_on(plugin, one_gpu(), pods.to_vec(), &objects);
    assert!(warning.contains("has to wait"), "{warning}");
}

#[test]
fn the_first_slice_of_an_update_can_be_without_devices() {
    let counters = json!([{ "name": "gpu-0", "counters": { "memory": { "value": "80Gi" } } }]);
    let mut objects = nvidia(vec![gpu(0)]);
    objects.push(slice(
        "new",
        NVIDIA,
        (2, 2),
        json!({ "sharedCounters": counters }),
    ));
    let shown = show(vec![pod("p", false, &[], one_gpu())], &objects);
    assert!(
        shown.blocked().contains("just updating its list"),
        "{}",
        shown.blocked()
    );
}

#[test]
fn a_gpu_for_virtual_machines_is_not_free_for_pods() {
    let device = json!({ "name": "gpu-vfio-0", "attributes": { "type": { "string": "vfio" } } });
    let shown = show(vec![pod("p", false, &[], one_gpu())], &nvidia(vec![device]));
    assert_eq!(
        shown.slots(),
        [("gpu.nvidia.com/vfio", 1, Some(0), Some(1))]
    );
    assert!(
        shown.blocked().contains("No node reports a usable"),
        "{}",
        shown.blocked()
    );
}

#[test]
fn a_driver_takes_over_from_a_plugin_that_stopped() {
    let mut stopped = node(json!({ "nvidia.com/gpu": "2" }));
    let Some(GpuFacts::Node { allocatable, .. }) = &mut stopped.gpu else {
        panic!("a node with GPUs")
    };
    allocatable.insert("nvidia.com/gpu".into(), 0);
    let objects = nvidia(vec![gpu(0), gpu(1)]);
    let shown = show_node(stopped, vec![], &objects, DeviceGaps::default());
    assert_eq!(shown.slots(), [("nvidia.com/gpu", 2, Some(0), Some(2))]);
}

/// A node whose device plugin stopped, with what the kubelet still reports.
fn node_after_plugin(capacity: Value) -> ResourceSummary {
    let mut stopped = node(capacity);
    if let Some(GpuFacts::Node { allocatable, .. }) = &mut stopped.gpu {
        allocatable.values_mut().for_each(|count| *count = 0);
    }
    stopped
}

#[test]
fn pods_of_an_old_plugin_keep_their_gpus_after_a_move_to_dra() {
    let mut objects = nvidia(vec![gpu(0), gpu(1), gpu(2)]);
    objects.push(claim("c", NVIDIA, &["gpu-2"], request(json!({}))));
    for left in ["0", "3"] {
        let after = node_after_plugin(json!({ "nvidia.com/gpu": left }));
        let pods = vec![
            pod("old", true, &[], one_gpu()),
            pod("new", true, &["c"], json!({})),
        ];
        let shown = show_node(after.clone(), pods.clone(), &objects, DeviceGaps::default());
        assert_eq!(shown.slots(), [("nvidia.com/gpu", 3, Some(2), Some(1))]);

        // The old Pod can be in a namespace that was not read
        let mut nodes = [after];
        let mut seen = pods[1..].to_vec();
        add_devices(&mut nodes, &mut seen, &objects, DeviceGaps::default());
        let overview = build_gpu_overview(Some(&nodes), PodsRead::Partial(&seen), &[], |_| true);
        assert_eq!(overview.nodes[0].slots[0].requested, None);
    }
}

#[test]
fn partitions_of_an_old_plugin_are_not_missing_if_dra_offers_them() {
    let mig = |i: usize| {
        let attributes = json!({ "type": { "string": "mig" }, "profile": { "string": "1g.5gb" }, "parentUUID": { "string": "GPU-0" } });
        json!({ "name": format!("mig-{i}"), "attributes": attributes })
    };
    let after = node_after_plugin(json!({ "nvidia.com/mig-1g.5gb": "2" }));
    let objects = nvidia(vec![mig(0), mig(1)]);
    let shown = show_node(after, vec![], &objects, DeviceGaps::default());
    assert_eq!(
        shown.slots(),
        [("gpu.nvidia.com/mig-1g.5gb", 2, Some(0), Some(2))]
    );
    assert!(shown.incidents.is_empty(), "{:?}", shown.incidents);

    // Nobody knows which of them an old Pod still has
    let old = pod("old", true, &[], json!({ "nvidia.com/mig-1g.5gb": "1" }));
    let after = node_after_plugin(json!({ "nvidia.com/mig-1g.5gb": "2" }));
    let shown = show_node(after, vec![old], &objects, DeviceGaps::default());
    let slots = &shown.node().slots;
    let held: Vec<_> = slots
        .iter()
        .map(|s| (s.resource.as_str(), s.requested))
        .collect();
    let expected = [
        ("gpu.nvidia.com/mig-1g.5gb", None),
        ("nvidia.com/mig-1g.5gb", Some(1)),
    ];
    assert_eq!(held, expected);
    assert_eq!(shown.overview.totals.unwrap().free_shares, None);
}

#[test]
fn claims_are_for_gpus_unless_they_surely_are_not() {
    let network = || {
        object(
            "DeviceClass",
            "net",
            json!({ "spec": { "selectors": [{ "cel": { "expression": "device.driver == \"dra.net\"" } }] } }),
        )
    };
    let asks =
        |class: &str| json!([{ "name": "r", "exactly": { "deviceClassName": class, "count": 1 } }]);
    let pending = |requests: Value| {
        object(
            "ResourceClaim",
            "c",
            json!({ "spec": { "devices": { "requests": requests } } }),
        )
    };
    let pods = [pod("p", false, &["c"], json!({}))];
    let found = |objects: &[ResourceSummary]| claims_gpus(&pods, objects);
    assert!(!found(&[network(), pending(asks("net"))]));
    let either = json!([{ "name": "r", "firstAvailable": [
        { "name": "a", "deviceClassName": "net", "count": 1 },
        { "name": "b", "deviceClassName": "gpu.nvidia.com", "count": 1 }
    ] }]);
    assert!(found(&[network(), pending(either)]));
    let any = object("DeviceClass", "any", json!({ "spec": {} }));
    assert!(found(&[any, pending(asks("any"))]));
    assert!(found(&[network()]), "the claim is not in the list");
    // It has a device, which is no GPU
    let mut card = json!({ "spec": { "devices": { "requests": asks("net") } } });
    card["status"] = json!({ "allocation": { "devices": { "results": [{ "driver": "dra.net", "pool": "n", "device": "eth1" }] } } });
    assert!(!found(&[object("ResourceClaim", "c", card)]));
}
