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
    gitPatch: patch,
    ...changes,
  };
}

function dialog(shown: ActionPreview) {
  return (
    <MutationPreviewDialog
      preview={shown}
      executing={false}
      refreshing={false}
      error={null}
      onCancel={() => {}}
      onConfirm={async () => {}}
      onRefresh={() => {}}
    />
  );
}

const button = () => screen.queryByRole('button', { name: 'Show patch for Git' });

describe('patch for Git', () => {
  beforeAll(() => {
    HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) {
      this.open = true;
    };
  });

  it('can be copied in Read-Only mode', async () => {
    const writeText = vi.fn(async (_: string) => {});
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    render(dialog(preview()));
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

  it('says if it could not be copied', async () => {
    const writeText = async () => Promise.reject(new Error('denied'));
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    render(dialog(preview()));
    fireEvent.click(button()!);
    fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
    expect(await screen.findByRole('button', { name: 'Copy failed' })).toBeInTheDocument();
  });

  it('closes when the preview is refreshed', () => {
    const view = render(dialog(preview()));
    fireEvent.click(button()!);
    expect(screen.getByRole('tabpanel')).toBeInTheDocument();
    view.rerender(dialog(preview({ previewId: 'p2' })));
    expect(screen.queryByRole('tabpanel')).not.toBeInTheDocument();
    expect(button()).toBeEnabled();
  });

  it('is not offered without one, and names the object to change instead', () => {
    const createdFrom = 'InferenceService ai/chat';
    render(dialog(preview({ gitPatch: null, gitopsOwner: { ...owner, createdFrom } })));
    expect(button()).not.toBeInTheDocument();
    expect(screen.getByText(/created from InferenceService ai\/chat, so change that one/)).toBeInTheDocument();
  });
});
