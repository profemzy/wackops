import type { GpuNode, GpuPod, GpuReading, NamespaceScope, RequestState, ResourceRef } from '@/types/ipc';

const allNamespaces: NamespaceScope = { kind: 'allNamespaces' };

export function ref(kind: string, name: string): ResourceRef {
  return {
    contextId: 'ctx',
    apiVersion: 'v1',
    kind,
    plural: `${kind.toLowerCase()}s`,
    namespace: kind === 'Node' ? null : 'ai',
    name,
    uid: `uid-${name}`,
    resourceVersion: '1',
  };
}

export function gpuPod(name: string, changes: Partial<GpuPod> = {}): GpuPod {
  return {
    target: ref('Pod', name),
    service: null,
    gpus: 1,
    requests: { 'nvidia.com/gpu': 1 },
    claims: {},
    devices: [],
    ready: true,
    health: 'healthy',
    statusLabel: 'Running',
    unscheduledReason: null,
    ...changes,
  };
}

export function gpuNode(changes: Partial<GpuNode> = {}): GpuNode {
  return {
    target: ref('Node', 'gpu-1'),
    health: 'healthy',
    statusLabel: 'Ready',
    acceptsPods: true,
    model: 'NVIDIA A100',
    family: 'ampere',
    memoryMib: 24564,
    driverVersion: null,
    cudaVersion: null,
    gpuCount: 4,
    sharing: 'exclusive',
    devicesUnknown: false,
    slots: [{ resource: 'nvidia.com/gpu', unit: 'gpu', capacity: 4, allocatable: 4, requested: 2, isDevice: false }],
    pods: [],
    platform: [],
    ...changes,
  };
}

export const forbidden = {
  code: 'FORBIDDEN',
  message: 'access is forbidden',
  httpStatus: 403,
  retryable: false,
  nextStep: null,
  correlationId: 'c',
};

/** An answer of the API with this data. */
export function answer<T>(contextId: string, generation: number, data: T, state: RequestState = 'live') {
  const error = state === 'live' ? null : forbidden;
  return { contextId, generation, scope: allNamespaces, state, data, lastSuccessAt: null, error, durationMs: 1 };
}

export function reading(changes: Partial<GpuReading> = {}): GpuReading {
  return {
    id: 'GPU-a',
    name: 'GPU 0',
    memoryUsedMib: 23743,
    memoryTotalMib: 24564,
    loadPercent: 97,
    temperatureCelsius: 61,
    powerWatts: 319,
    repairFailed: false,
    lastErrorCode: null,
    pods: ['ai/chat-0'],
    partitions: [],
    ...changes,
  };
}
