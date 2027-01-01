import { fireEvent, render, screen } from '@testing-library/react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { MutationPreviewDialog } from '@/components/MutationPreviewDialog';
import type { ActionPreview, GitOpsOwner, GitPatch } from '@/types/ipc';

const owner: GitOpsOwner = { tool: 'Argo CD', app: 'shop', appNamespace: null, createdFrom: null, usesHelm: false };

const patch: GitPatch = {
  kustomize: 'patches: []',
  jsonPatch: '[{"op":"add"}]',
  description: '## Scale it',
  notes: ['Look for the value that sets them.'],
};

function preview(changes: Partial<ActionPreview> = {}): ActionPreview {
  return {
    previewId: 'p1',
    contextId: 'c',
    target: {
      contextId: 'c',
      apiVersion: 'apps/v1',
      kind: 'Deployment',
      plural: 'deployments',
      namespace: 'shop',
      name: 'api',
      uid: 'u',
      resourceVersion: '1',
    },
    mutationKind: 'scale',
    summary: 'Scale it',
    impactLines: [],
    diffLines: [],
    dryRunPassed: true,
    dryRunMessage: '',
    rbacVerdict: { status: 'allowed' },
    writeModeActive: false,
    isNoop: false,
    requiresTypedConfirmation: false,
    blockedReason: 'Read-Only mode is active.',
    canExecute: false,
    gitopsOwner: owner,
    ...changes,
  };
}

function dialog(shown: ActionPreview, onGetGitPatch: () => Promise<GitPatch>) {
  return (
    <MutationPreviewDialog
      preview={shown}
      executing={false}
      refreshing={false}
      error={null}
      onCancel={() => {}}
      onConfirm={async () => {}}
      onRefresh={() => {}}
      onGetGitPatch={onGetGitPatch}
    />
  );
}

const button = () => screen.queryByRole('button', { name: 'Get patch for Git' });

describe('patch for Git', () => {
  beforeAll(() => {
    HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) {
      this.open = true;
    };
  });

  it('can be copied in Read-Only mode', async () => {
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    render(dialog(preview(), async () => patch));
    expect(screen.getByText('Managed by Argo CD: shop.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Apply change' })).toBeDisabled();

    fireEvent.click(button()!);
    expect(await screen.findByRole('tabpanel')).toHaveTextContent('patches: []');
    expect(screen.getByText('Look for the value that sets them.')).toBeInTheDocument();
    expect(button()).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('tab', { name: 'Pull request text' }));
    fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
    expect(await screen.findByRole('button', { name: 'Copied' })).toBeInTheDocument();
    expect(writeText).toHaveBeenCalledWith('## Scale it');
  });

  it('belongs only to the preview it was made for', async () => {
    let finish = (_: GitPatch) => {};
    const view = render(dialog(preview(), () => new Promise((resolve) => (finish = resolve))));
    fireEvent.click(button()!);
    view.rerender(dialog(preview({ previewId: 'p2' }), async () => patch));
    finish(patch);
    await Promise.resolve();
    expect(screen.queryByRole('tabpanel')).not.toBeInTheDocument();
    expect(button()).toBeEnabled();
  });

  it('shows why there is none', async () => {
    render(dialog(preview(), async () => Promise.reject({ message: 'Cluster unreachable' })));
    fireEvent.click(button()!);
    expect(await screen.findByRole('alert', { name: '' })).toBeInTheDocument();
    expect(screen.getByText('Cluster unreachable')).toBeInTheDocument();
    expect(button()).toBeEnabled();
  });

  it.each<[string, Partial<ActionPreview>]>([
    ['a deletion', { mutationKind: 'delete' }],
    ['a change that changes nothing', { isNoop: true }],
    ['a Secret', { target: { ...preview().target, kind: 'Secret' } }],
    ['an object that another one creates', { gitopsOwner: { ...owner, createdFrom: 'InferenceService ai/chat' } }],
  ])('is not offered for %s', (_, changes) => {
    render(dialog(preview(changes), async () => patch));
    expect(button()).not.toBeInTheDocument();
  });

  it('names the object to change instead of one that another object creates', () => {
    render(dialog(preview({ gitopsOwner: { ...owner, createdFrom: 'InferenceService ai/chat' } }), async () => patch));
    expect(screen.getByText(/created from InferenceService ai\/chat, so change that one/)).toBeInTheDocument();
  });
});
