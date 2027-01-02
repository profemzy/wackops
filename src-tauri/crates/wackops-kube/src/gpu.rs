//! Reads GPU facts from Nodes, Pods and AI services.

use crate::dra::claims_of;
use chrono::{DateTime, Utc};
use serde_json::Value;
use wackops_domain::{
    GpuCounts, GpuFacts, LONGEST_PLAUSIBLE_LOAD_SECONDS, PodGpuFacts, StartStep, StartStepKind,
    StartStepState,
};

pub fn is_gpu_resource(name: &str) -> bool {
    matches!(
        name,
        "nvidia.com/gpu"
            | "nvidia.com/gpu.shared"
            | "amd.com/gpu"
            | "gpu.intel.com/i915"
            | "gpu.intel.com/xe"
            | "intel.com/gpu"
            | "intel.com/xe"
    ) || name.starts_with("nvidia.com/mig-")
        // AMD can name partitions after their compute and memory mode, such as cpx_nps4
        || (name.starts_with("amd.com/") && name.contains("_nps"))
}

/// Resources that a DeviceClass can name, so that Pods which ask for them get a device.
fn can_stand_for_devices(name: &str) -> bool {
    let is_named_by_class = name
        .split_once('/')
        .is_some_and(|(domain, _)| !domain.ends_with("kubernetes.io"));
    (is_named_by_class && !is_gpu_resource(name)) || name.starts_with(CLASS_RESOURCE)
}

/// Every DeviceClass has a resource with this in front of its name.
pub const CLASS_RESOURCE: &str = "deviceclass.resource.kubernetes.io/";

fn counts(resources: Option<&Value>, is_wanted: fn(&str) -> bool) -> GpuCounts {
    resources
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(name, _)| is_wanted(name))
        .filter_map(|(name, quantity)| Some((name.clone(), whole_number(quantity)?)))
        .collect()
}

/// Reads a quantity. Kubernetes shortens them, so 2000 can be `2k`.
pub fn whole_number(quantity: &Value) -> Option<i64> {
    if let Some(number) = quantity.as_i64() {
        return Some(number);
    }
    let text = quantity.as_str()?;
    let end = text
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+')))
        .unwrap_or(text.len());
    let (number, suffix) = text.split_at(end);
    let number: f64 = number.parse().ok()?;
    let value = match suffix {
        "" => number,
        "n" => number / 1e9,
        "u" => number / 1e6,
        "m" => number / 1e3,
        "k" => number * 1e3,
        "M" => number * 1e6,
        "G" => number * 1e9,
        "T" => number * 1e12,
        "P" => number * 1e15,
        "E" => number * 1e18,
        "Ki" => number * 1024.0,
        "Mi" => number * 1024f64.powi(2),
        "Gi" => number * 1024f64.powi(3),
        "Ti" => number * 1024f64.powi(4),
        "Pi" => number * 1024f64.powi(5),
        "Ei" => number * 1024f64.powi(6),
        _ => {
            let exponent = suffix.strip_prefix(['e', 'E'])?.parse().ok()?;
            number * 10f64.powi(exponent)
        }
    };
    // Above this a floating point number no longer holds every whole number
    let is_exact = value.fract() == 0.0 && value.abs() <= 2f64.powi(53);
    is_exact.then_some(value as i64)
}

pub fn node_facts(data: &Value) -> GpuFacts {
    GpuFacts::Node {
        capacity: counts(data.pointer("/status/capacity"), is_gpu_resource),
        allocatable: counts(data.pointer("/status/allocatable"), is_gpu_resource),
        devices: None,
    }
}

pub fn pod_facts(data: &Value) -> GpuFacts {
    let text = |pointer| data.pointer(pointer).and_then(Value::as_str);
    let scheduled = condition(data, "PodScheduled");
    let server = containers(data, "containers").iter().find_map(server_of);
    GpuFacts::Pod(PodGpuFacts {
        requests: pod_requests(data, is_gpu_resource),
        other_requests: pod_requests(data, can_stand_for_devices),
        claims: claims_of(data),
        claimed: Default::default(),
        devices: Vec::new(),
        is_selective: false,
        finished: matches!(text("/status/phase"), Some("Succeeded" | "Failed")),
        ready: condition(data, "Ready").and_then(|c| c.get("status")?.as_str()) == Some("True"),
        runtime_class: text("/spec/runtimeClassName").map(String::from),
        server: server.map(String::from),
        start: start_steps(data, server.is_some()),
        held_back: scheduled.and_then(|c| c.get("reason")?.as_str()) == Some("SchedulingGated"),
        unscheduled_reason: scheduled
            .filter(|c| c.get("status").and_then(Value::as_str) == Some("False"))
            .and_then(|c| c.get("message").or_else(|| c.get("reason")))
            .and_then(Value::as_str)
            .map(String::from),
    })
}

pub fn template_facts(data: &Value) -> GpuFacts {
    let template = data.pointer("/spec/template").unwrap_or(&Value::Null);
    let server = containers(template, "containers")
        .iter()
        .find_map(server_of);
    GpuFacts::Template {
        requests: pod_requests(template, is_gpu_resource),
        other_requests: pod_requests(template, can_stand_for_devices),
        is_selective: false,
        server: server.map(String::from),
    }
}

/// KServe keeps the last failure after the model recovered, so it only counts while it blocks.
pub fn service_facts(data: &Value) -> GpuFacts {
    let status = data.pointer("/status/modelStatus");
    let text = |pointer| status?.pointer(pointer)?.as_str();
    let transition = text("/transitionStatus");
    let blocked = matches!(transition, Some("BlockedByFailedLoad" | "InvalidSpec"))
        || ["/states/activeModelState", "/states/targetModelState"]
            .into_iter()
            .any(|state| text(state) == Some("FailedToLoad"));
    let load_failure = blocked.then(|| {
        let reason = text("/lastFailureInfo/reason")
            .or(transition)
            .unwrap_or("FailedToLoad");
        match status.and_then(|s| s.pointer("/lastFailureInfo/exitCode")?.as_i64()) {
            Some(code) => format!("{reason} (exit code {code})"),
            None => reason.to_string(),
        }
    });
    let ready = condition(data, "Ready");
    let not_ready = ready.filter(|c| c.get("status").and_then(Value::as_str) != Some("True"));
    let texts = ["message", "reason"].into_iter();
    let mut texts = texts.filter_map(|field| not_ready?.get(field)?.as_str());
    GpuFacts::Service {
        load_failure,
        not_ready_reason: texts.find(|t| !t.is_empty()).map(String::from),
        is_undecided: ready.and_then(|c| c.get("status")?.as_str()) == Some("Unknown"),
    }
}

pub fn condition<'a>(data: &'a Value, name: &str) -> Option<&'a Value> {
    data.pointer("/status/conditions")?
        .as_array()?
        .iter()
        .find(|c| c.get("type").and_then(Value::as_str) == Some(name))
}

fn containers<'a>(data: &'a Value, field: &str) -> &'a [Value] {
    data.pointer(&format!("/spec/{field}"))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn container_requests(container: &Value, is_wanted: fn(&str) -> bool) -> GpuCounts {
    let mut found = counts(container.pointer("/resources/limits"), is_wanted);
    found.extend(counts(container.pointer("/resources/requests"), is_wanted));
    found
}

fn is_sidecar(init_container: &Value) -> bool {
    init_container.get("restartPolicy").and_then(Value::as_str) == Some("Always")
}

/// Kubernetes reserves the larger of what the containers need together and what any init container
/// needs. Init containers that keep running (sidecars) count toward both.
pub fn pod_requests(data: &Value, is_wanted: fn(&str) -> bool) -> GpuCounts {
    let container_requests = |c| container_requests(c, is_wanted);
    let mut running = GpuCounts::new();
    let mut peak = GpuCounts::new();
    for c in containers(data, "initContainers") {
        for (name, count) in container_requests(c) {
            let before = running.entry(name.clone()).or_default();
            let needed = *before + count;
            if is_sidecar(c) {
                *before = needed;
            }
            let peak = peak.entry(name).or_default();
            *peak = needed.max(*peak);
        }
    }
    for c in containers(data, "containers") {
        for (name, count) in container_requests(c) {
            *running.entry(name).or_default() += count;
        }
    }
    for (name, count) in running {
        let peak = peak.entry(name).or_default();
        *peak = count.max(*peak);
    }
    peak.retain(|_, count| *count > 0);
    peak
}

fn server_of(container: &Value) -> Option<&'static str> {
    ai_server(container.get("image")?.as_str()?)
}

fn ai_server(image: &str) -> Option<&'static str> {
    let name = image.rsplit('/').next()?.to_ascii_lowercase();
    [
        ("litellm", "LiteLLM"),
        ("vllm", "vLLM"),
        ("llama.cpp", "llama.cpp"),
        ("llama-cpp", "llama.cpp"),
        ("ollama", "Ollama"),
        ("tritonserver", "Triton"),
        ("text-generation-inference", "TGI"),
        ("sglang", "SGLang"),
    ]
    .into_iter()
    .find_map(|(prefix, server)| name.starts_with(prefix).then_some(server))
}

fn copies_model_files(container: &str) -> bool {
    container == "storage-initializer"
        || container.contains("model")
        || (container.starts_with("stage-") && container.contains("artifact"))
}

/// The container that loads the model. A proxy can be listed before it.
fn main_container(data: &Value) -> Option<&Value> {
    let all = containers(data, "containers");
    let named = |c: &&Value| {
        let name = c.get("name").and_then(Value::as_str);
        matches!(name, Some("kserve-container" | "main"))
    };
    all.iter()
        .find(|c| server_of(c).is_some())
        .or_else(|| {
            all.iter()
                .find(|c| !container_requests(c, is_gpu_resource).is_empty())
        })
        .or_else(|| all.iter().find(named))
        .or_else(|| all.first())
}

fn start_steps(data: &Value, is_ai_server: bool) -> Vec<StartStep> {
    let status = |field: &str, name: &str| {
        data.pointer(&format!("/status/{field}"))?
            .as_array()?
            .iter()
            .find(|s| s.get("name").and_then(Value::as_str) == Some(name))
    };
    let name_of = |c: &Value| c.get("name").and_then(Value::as_str).map(String::from);

    let mut steps: Vec<StartStep> = containers(data, "initContainers")
        .iter()
        .filter(|c| !is_sidecar(c))
        .filter_map(name_of)
        .filter(|name| copies_model_files(name))
        .map(|name| file_step(status("initContainerStatuses", &name), name))
        .collect();
    if (is_ai_server || !steps.is_empty())
        && let Some(name) = main_container(data).and_then(name_of)
    {
        steps.push(load_step(
            status("containerStatuses", &name),
            name,
            condition(data, "Ready"),
        ));
    }
    steps
}

fn file_step(status: Option<&Value>, container: String) -> StartStep {
    let ended = status.and_then(|s| s.pointer("/state/terminated"));
    let exit_code = ended.and_then(|t| t.get("exitCode")?.as_i64());
    let mut step = container_step(status, StartStepKind::ModelFiles, container);
    if let Some(ended) = ended {
        step.state = if exit_code == Some(0) {
            StartStepState::Done
        } else {
            StartStepState::Failed
        };
        step.exit_code = exit_code;
        step.seconds = seconds_between(time(ended.get("startedAt")), time(ended.get("finishedAt")));
    }
    step
}

/// `ready` is the Ready condition of the Pod.
fn load_step(status: Option<&Value>, container: String, ready: Option<&Value>) -> StartStep {
    let mut step = container_step(status, StartStepKind::Load, container);
    let started = time(status.and_then(|s| s.pointer("/state/running/startedAt")));
    let changed = time(ready.and_then(|c| c.get("lastTransitionTime")));
    match ready.and_then(|c| c.get("status")?.as_str()) {
        Some("True") => {
            step.state = StartStepState::Done;
            step.seconds =
                seconds_between(started, changed).filter(|s| *s <= LONGEST_PLAUSIBLE_LOAD_SECONDS);
            step.exit_code = None;
        }
        // The condition only changes after the start if the Pod was ready in between
        Some("False") if started.is_some_and(|s| changed.is_some_and(|c| c > s)) => {
            step.state = StartStepState::LostReady;
            step.seconds = seconds_between(changed, Some(Utc::now()));
        }
        _ => {}
    }
    step
}

fn container_step(status: Option<&Value>, kind: StartStepKind, container: String) -> StartStep {
    let at = |pointer| status.and_then(|s: &Value| s.pointer(pointer));
    // A container that ended waits for its next try, and only the last one says why
    let failed = at("/state/terminated").or_else(|| at("/lastState/terminated"));
    let exit_code = failed.and_then(|t| t.get("exitCode")?.as_i64());
    let (state, seconds) = if let Some(running) = at("/state/running") {
        let started = time(running.get("startedAt"));
        (
            StartStepState::Running,
            seconds_between(started, Some(Utc::now())),
        )
    } else if failed.is_some() {
        (StartStepState::Failed, None)
    } else {
        (StartStepState::Waiting, None)
    };
    StartStep {
        kind,
        container,
        state,
        seconds,
        exit_code,
    }
}

fn time(value: Option<&Value>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value?.as_str()?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn seconds_between(start: Option<DateTime<Utc>>, end: Option<DateTime<Utc>>) -> Option<i64> {
    Some((end? - start?).num_seconds()).filter(|s| *s >= 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_numbers_that_kubernetes_shortened() {
        for (text, expected) in [
            (json!(8), Some(8)),
            (json!("8"), Some(8)),
            (json!("2k"), Some(2000)),
            (json!("1Ki"), Some(1024)),
            (json!("1.5k"), Some(1500)),
            (json!("3000m"), Some(3)),
            (json!("2e3"), Some(2000)),
            (json!("2E"), None),
            (json!("500m"), None),
            (json!("8 GPUs"), None),
            (json!(""), None),
            (json!(null), None),
        ] {
            assert_eq!(whole_number(&text), expected, "{text}");
        }
    }
}
