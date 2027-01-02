//! Reads GPUs from the objects of Dynamic Resource Allocation (DRA), API version `v1`.

use crate::gpu::whole_number;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use wackops_domain::{
    ClaimUse, ClaimedDevice, Counters, Device, DeviceAsk, DeviceClaim, DeviceClass, DevicePick,
    DeviceSlice, DeviceTaint, GpuFacts, GpuUnit, HealthStatus,
};

/// Drivers are named like `gpu.nvidia.com`. Others hand out network cards or whole compute domains.
fn is_gpu_driver(name: &str) -> bool {
    name.split_once('.')
        .is_some_and(|(first, _)| first.contains("gpu"))
}

fn items<'a>(value: &'a Value, pointer: &str) -> &'a [Value] {
    let list = value.pointer(pointer).and_then(Value::as_array);
    list.map_or(&[], Vec::as_slice)
}

fn text(value: &Value, pointer: &str) -> Option<String> {
    Some(value.pointer(pointer)?.as_str()?.to_string())
}

/// Status, health and GPU facts of an object in the group `resource.k8s.io`.
pub(crate) fn device_object(kind: &str, data: &Value) -> (String, HealthStatus, Option<GpuFacts>) {
    let facts = match kind {
        "ResourceSlice" => device_slice(data).map(GpuFacts::DeviceSlice),
        "ResourceClaim" => Some(GpuFacts::DeviceClaim(device_claim(data))),
        "DeviceClass" => device_class(data)
            .map(GpuFacts::DeviceClass)
            .or_else(|| names_a_driver(data).then_some(GpuFacts::OtherDeviceClass)),
        "DeviceTaintRule" => device_taint(data).map(GpuFacts::DeviceTaint),
        _ => None,
    };
    let (label, health) = match kind {
        "ResourceClaim" if !items(data, "/status/reservedFor").is_empty() => {
            ("In use", HealthStatus::Healthy)
        }
        "ResourceClaim" if data.pointer("/status/allocation").is_some() => {
            ("Allocated", HealthStatus::Healthy)
        }
        // Without a Pod that uses it, a claim stays like this
        "ResourceClaim" => ("Pending", HealthStatus::Info),
        _ => ("Observed", HealthStatus::Info),
    };
    (label.into(), health, facts)
}

/// The claims that a Pod names, that were made for it, or that stand for its resources.
pub(crate) fn claims_of(pod: &Value) -> Vec<ClaimUse> {
    let names = |pointer: &str, is_own: bool| {
        let claims = items(pod, pointer).iter();
        let names = claims.filter_map(|claim| text(claim, "/resourceClaimName"));
        let used = names.map(|name| ClaimUse {
            name,
            is_own,
            stands_for: Vec::new(),
        });
        used.collect::<Vec<_>>()
    };
    let mut found = names("/spec/resourceClaims", false);
    found.extend(names("/status/resourceClaimStatuses", true));
    if let Some(name) = text(pod, "/status/extendedResourceClaimStatus/resourceClaimName") {
        let mappings = items(pod, "/status/extendedResourceClaimStatus/requestMappings");
        found.push(ClaimUse {
            name,
            is_own: true,
            stands_for: mappings
                .iter()
                .filter_map(|m| text(m, "/resourceName"))
                .collect(),
        });
    }
    let mut names = BTreeSet::new();
    found.retain(|used| names.insert(used.name.clone()));
    found
}

fn device_slice(data: &Value) -> Option<DeviceSlice> {
    let spec = data.get("spec")?;
    let driver = text(spec, "/driver").filter(|d| is_gpu_driver(d))?;
    let node = text(spec, "/nodeName");
    let devices = items(spec, "/devices")
        .iter()
        .filter_map(|d| device(d, &driver, node.as_deref()))
        .collect();
    Some(DeviceSlice {
        node,
        pool: text(spec, "/pool/name")?,
        generation: spec.pointer("/pool/generation")?.as_i64()?,
        slice_count: spec
            .pointer("/pool/resourceSliceCount")
            .and_then(Value::as_u64)
            .unwrap_or(1) as usize,
        counters: counters(items(spec, "/sharedCounters"), "/name"),
        devices,
        driver,
    })
}

/// `None` for a device that no node has, or that is no GPU.
fn device(data: &Value, driver: &str, node: Option<&str>) -> Option<Device> {
    let node = text(data, "/nodeName").or(node.map(String::from))?;
    // Drivers can write the names of their own attributes with or without their domain
    let entry = |field: &str, name: &str| {
        let all = data.get(field)?;
        all.get(name)
            .or_else(|| all.get(format!("{driver}/{name}")))
    };
    let attribute = |name: &str| {
        let value = entry("attributes", name)?;
        let value = value.get("string").or_else(|| value.get("version"))?;
        Some(value.as_str()?.to_string()).filter(|v| !v.is_empty())
    };
    let kind = attribute("type").unwrap_or_default();
    // Gives a monitoring Pod access to all GPUs
    if kind == "admin" {
        return None;
    }
    // Only virtual machines can use a GPU that is offered like this
    let is_for_machines = kind == "vfio";
    let profile = ["profile", "partitionProfile", "computePartition"]
        .into_iter()
        .find_map(attribute);
    let is_part = match kind.as_str() {
        // Intel offers virtual functions of a GPU
        "mig" | "vf" => true,
        // AMD calls a GPU that is not split `spx`
        kind if kind.contains("partition") => {
            !profile.as_ref().is_some_and(|p| p.starts_with("spx"))
        }
        // The example driver of Kubernetes has no type
        _ => entry("attributes", "partition").is_some(),
    };
    let is_shared = data.get("allowMultipleAllocations") == Some(&Value::Bool(true));
    let name = text(data, "/name")?;
    let uses = counters(items(data, "/consumesCounters"), "/counterSet");
    let set = uses.keys().next().map(|(set, _)| set.clone());
    let memory = entry("capacity", "memory").and_then(|m| whole_number(m.get("value")?));
    Some(Device {
        unit: match (is_part, is_shared) {
            (_, true) => GpuUnit::Share,
            (true, _) => GpuUnit::Partition,
            _ => GpuUnit::Gpu,
        },
        gpu: set
            .or_else(|| attribute("parentUUID"))
            // A driver can list one GPU for containers and again for virtual machines
            .or_else(|| attribute("resource.kubernetes.io/pciBusID").filter(|_| !is_part))
            .or_else(|| (!is_part).then(|| name.clone())),
        profile: match is_for_machines {
            true => Some(kind),
            false => profile.filter(|_| is_part),
        },
        model: attribute("productName").or_else(|| attribute("model")),
        memory_mib: memory.map(|bytes| bytes / (1024 * 1024)),
        driver_version: attribute("driverVersionFull").or_else(|| attribute("driverVersion")),
        cuda_version: attribute("cudaDriverVersion"),
        shared_capacity: match is_shared {
            true => amounts(data.get("capacity")),
            false => BTreeMap::new(),
        },
        tainted: items(data, "/taints").iter().any(keeps_pods_away),
        name,
        node,
        uses,
    })
}

fn keeps_pods_away(taint: &Value) -> bool {
    matches!(
        taint.get("effect").and_then(Value::as_str),
        Some("NoSchedule" | "NoExecute")
    )
}

fn counters(sets: &[Value], name: &str) -> Counters {
    let mut found = Counters::new();
    for set in sets {
        let Some(set_name) = text(set, name) else {
            continue;
        };
        for (counter, amount) in amounts(set.get("counters")) {
            found.insert((set_name.clone(), counter), amount);
        }
    }
    found
}

/// Quantities by name, either plain or in a field `value`.
fn amounts(value: Option<&Value>) -> BTreeMap<String, i64> {
    let entries = value.and_then(Value::as_object).into_iter().flatten();
    entries
        .filter_map(|(name, amount)| {
            let amount = amount.get("value").unwrap_or(amount);
            Some((name.clone(), whole_number(amount)?))
        })
        .collect()
}

fn device_claim(data: &Value) -> DeviceClaim {
    let devices = items(data, "/status/allocation/devices/results")
        .iter()
        // A monitoring Pod with admin access takes no device from others
        .filter(|d| d.get("adminAccess") != Some(&Value::Bool(true)))
        .filter_map(|d| {
            Some(ClaimedDevice {
                driver: text(d, "/driver").filter(|d| is_gpu_driver(d))?,
                pool: text(d, "/pool")?,
                device: text(d, "/device")?,
                used_capacity: amounts(d.get("consumedCapacity")),
            })
        });
    // Two devices that must be alike, for example on the same PCI bus
    let has_constraints = !items(data, "/spec/devices/constraints").is_empty();
    let asks = items(data, "/spec/devices/requests")
        .iter()
        .filter_map(|request| {
            let choices = items(request, "/firstAvailable");
            let choice = request.get("exactly").or_else(|| choices.first())?;
            let admin = choice.get("adminAccess") == Some(&Value::Bool(true));
            (!admin).then_some(DeviceAsk {
                class: text(choice, "/deviceClassName")?,
                other_classes: choices
                    .iter()
                    .skip(1)
                    .filter_map(|c| text(c, "/deviceClassName"))
                    .collect(),
                count: choice.get("count").and_then(Value::as_i64).unwrap_or(1),
                is_selective: has_constraints
                    || choices.len() > 1
                    || !items(choice, "/selectors").is_empty()
                    || !items(choice, "/tolerations").is_empty()
                    || choice.get("capacity").is_some()
                    || choice.get("allocationMode").and_then(Value::as_str) == Some("All"),
            })
        });
    let pods = items(data, "/status/reservedFor").iter();
    DeviceClaim {
        is_allocated: data.pointer("/status/allocation").is_some(),
        devices: devices.collect(),
        asks: asks.collect(),
        pods: pods.filter_map(|p| text(p, "/uid")).collect(),
    }
}

fn conditions(class: &Value) -> Vec<&str> {
    let selectors = items(class, "/spec/selectors").iter();
    selectors
        .filter_map(|selector| selector.pointer("/cel/expression")?.as_str())
        .collect()
}

fn names_a_driver(class: &Value) -> bool {
    conditions(class).iter().any(|condition| {
        let compact: String = condition.split_whitespace().collect();
        compact.replace('"', "'").contains("device.driver=='")
    })
}

/// A class is a list of conditions, and the ones for GPUs name their driver.
fn device_class(data: &Value) -> Option<DeviceClass> {
    let conditions = conditions(data);
    let driver = conditions.iter().find_map(|condition| {
        let mut quoted = condition.split(['\'', '"']).skip(1).step_by(2);
        quoted.find(|name| is_gpu_driver(name)).map(String::from)
    })?;
    let of_driver = format!("device.driver=='{driver}'");
    let is_whole = format!("device.attributes['{driver}'].type=='gpu'");
    let compact = |c: &&str| c.replace('"', "'").split_whitespace().collect::<String>();
    let all = conditions.iter().map(compact).collect::<Vec<_>>();
    let parts: Vec<&str> = all.iter().flat_map(|c| c.split("&&")).collect();
    let picks = match parts.iter().all(|p| *p == of_driver || *p == is_whole) {
        true if parts.contains(&is_whole.as_str()) => DevicePick::WholeGpus,
        true => DevicePick::Any,
        false => DevicePick::Certain,
    };
    Some(DeviceClass {
        driver,
        picks,
        extended_resource: text(data, "/spec/extendedResourceName"),
    })
}

fn device_taint(data: &Value) -> Option<DeviceTaint> {
    let spec = data.get("spec")?;
    spec.get("taint").filter(|t| keeps_pods_away(t))?;
    // An empty selector matches every device, but a missing one matches none
    let selector = spec.get("deviceSelector")?;
    // Only alpha versions had these, and without them the rule would match too much
    if ["deviceClassName", "selectors"]
        .iter()
        .any(|field| selector.get(field).is_some())
    {
        return None;
    }
    Some(DeviceTaint {
        driver: text(selector, "/driver"),
        pool: text(selector, "/pool"),
        device: text(selector, "/device"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn devices(driver: &str, devices: Value) -> Vec<Device> {
        let data = json!({ "spec": { "driver": driver, "nodeName": "n", "pool": { "name": "n", "generation": 1 }, "devices": devices } });
        device_slice(&data).map_or(Vec::new(), |slice| slice.devices)
    }

    #[test]
    fn reads_whole_gpus_and_partitions_of_nvidia() {
        let found = devices(
            "gpu.nvidia.com",
            json!([
                { "name": "gpu-0", "attributes": { "type": { "string": "gpu" }, "productName": { "string": "NVIDIA A100" }, "driverVersion": { "version": "580.1.2" }, "cudaDriverVersion": { "version": "13.0.0" } }, "capacity": { "memory": { "value": "40Gi" } } },
                { "name": "gpu-1-mig-1g10gb-19-0", "attributes": { "gpu.nvidia.com/type": { "string": "mig" }, "gpu.nvidia.com/profile": { "string": "1g.10gb" }, "gpu.nvidia.com/parentUUID": { "string": "GPU-1" } }, "taints": [{ "key": "gpu.nvidia.com/xid", "value": "63", "effect": "NoSchedule" }] },
                { "name": "admin", "attributes": { "type": { "string": "admin" } } },
            ]),
        );
        let [gpu, part] = &found[..] else {
            panic!("the admin device is no GPU")
        };
        assert_eq!(
            (gpu.unit, gpu.gpu.as_deref()),
            (GpuUnit::Gpu, Some("gpu-0"))
        );
        assert_eq!(
            (gpu.model.as_deref(), gpu.memory_mib),
            (Some("NVIDIA A100"), Some(40 * 1024))
        );
        assert_eq!(gpu.driver_version.as_deref(), Some("580.1.2"));
        assert!(!gpu.tainted);
        assert_eq!(
            (part.unit, part.gpu.as_deref()),
            (GpuUnit::Partition, Some("GPU-1"))
        );
        assert_eq!(part.profile.as_deref(), Some("1g.10gb"));
        assert!(part.tainted);
    }

    #[test]
    fn a_gpu_of_amd_that_is_not_split_is_whole() {
        let gpu = |kind: &str, profile: &str| json!({ "name": "gpu-1-128", "attributes": { "type": { "string": kind }, "partitionProfile": { "string": profile } } });
        let found = devices(
            "gpu.amd.com",
            json!([
                gpu("amdgpu", "spx_nps1"),
                gpu("amdgpu-partition", "cpx_nps4")
            ]),
        );
        let units: Vec<_> = found
            .iter()
            .map(|d| (d.unit, d.profile.as_deref()))
            .collect();
        assert_eq!(
            units,
            [(GpuUnit::Gpu, None), (GpuUnit::Partition, Some("cpx_nps4"))]
        );
        // No attribute names the GPU that the partition is on
        assert_eq!(found[1].gpu, None);
    }

    #[test]
    fn other_devices_are_no_gpus() {
        for driver in ["compute-domain.nvidia.com", "dra.net", "gaudi.intel.com"] {
            assert!(
                devices(driver, json!([{ "name": "a" }])).is_empty(),
                "{driver}"
            );
        }
        let class = |condition: &str| {
            device_class(
                &json!({ "spec": { "selectors": [{ "cel": { "expression": condition } }] } }),
            )
        };
        assert_eq!(class("device.driver == 'dra.net'"), None);
        let gpus = class("device.driver == \"gpu.intel.com\"").unwrap();
        assert_eq!(gpus.driver, "gpu.intel.com");
    }

    #[test]
    fn a_claim_with_admin_access_holds_nothing() {
        let claim = device_claim(&json!({
            "spec": { "devices": { "requests": [
                { "name": "a", "exactly": { "deviceClassName": "gpu.nvidia.com", "adminAccess": true } },
                { "name": "b", "firstAvailable": [{ "name": "big", "deviceClassName": "gpu.nvidia.com", "count": 2, "selectors": [{}] }, { "name": "small", "deviceClassName": "mig.nvidia.com" }] },
            ] } },
            "status": { "allocation": { "devices": { "results": [{ "driver": "gpu.nvidia.com", "pool": "n", "device": "gpu-0", "adminAccess": true }] } } }
        }));
        assert!(claim.devices.is_empty());
        let asks: Vec<_> = claim
            .asks
            .iter()
            .map(|a| (a.class.as_str(), a.count, a.is_selective))
            .collect();
        assert_eq!(asks, [("gpu.nvidia.com", 2, true)]);
    }

    #[test]
    fn a_taint_rule_counts_only_if_it_keeps_pods_away() {
        let rule = |effect: &str, selector: Value| {
            device_taint(
                &json!({ "spec": { "deviceSelector": selector, "taint": { "key": "k", "effect": effect } } }),
            )
        };
        assert!(rule("NoSchedule", json!({ "pool": "n" })).is_some());
        assert!(rule("None", json!({ "pool": "n" })).is_none());
        assert!(rule("NoExecute", Value::Null).is_some_and(|t| t.pool.is_none()));
        assert!(
            device_taint(&json!({ "spec": { "taint": { "effect": "NoSchedule" } } })).is_none()
        );
    }
}
