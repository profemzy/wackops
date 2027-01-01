import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { setApiClientForTesting, type WackOpsApi } from '@/api/client';
import { BlastRadiusSection } from '@/components/BlastRadiusSection';
import type { AffectedObject, BlastRadius } from '@/types/ipc';

function affected(kind: string, name: string, effect: string, isLoss: boolean): AffectedObject {
  const resource = {
    contextId: 'demo',
    apiVersion: 'v1',
    kind,
    plural: `${kind.toLowerCase()}s`,
    namespace: 'shop',
    name,
    uid: `${kind}-${name}`,
    resourceVersion: null,
  };
  return { resource, effect, isLoss };
}

function answer(getBlastRadius: WackOpsApi['getBlastRadius']) {
  setApiClientForTesting({ getBlastRadius } as WackOpsApi);
}

const empty: BlastRadius = { facts: [], affected: [], unread: [] };

describe('BlastRadiusSection', () => {
  it('shows what depends on the Pods before them, and the rest on request', async () => {
    const pods = Array.from({ length: 7 }, (_, i) => affected('Pod', `p${i}`, 'Stops.', true));
    const service = affected('Service', 'web', 'Has no ready Pods left.', true);
    answer(async () => ({ ...empty, facts: ['Stops 7 running Pods.'], affected: [...pods, service] }));
    render(<BlastRadiusSection previewId="p1" />);

    expect(screen.getByText('Checking...')).toBeInTheDocument();
    expect(await screen.findByText('Stops 7 running Pods.')).toBeInTheDocument();
    expect(screen.getAllByRole('img', { name: 'Loss' })[0]!.closest('li')).toHaveTextContent(
      'Service/web: Has no ready Pods left.',
    );
    expect(screen.queryByText('Pod/p6')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Show all 8' }));
    expect(screen.getByText('Pod/p6')).toBeInTheDocument();
  });

  it('never says that nothing is affected if something could not be read', async () => {
    answer(async () => ({ ...empty, unread: ['Services', 'Ingresses'] }));
    render(<BlastRadiusSection previewId="p1" />);
    expect(
      await screen.findByText('Could not read Services, Ingresses, so it may affect other objects.'),
    ).toBeInTheDocument();
    expect(screen.queryByText('Nothing else found.')).not.toBeInTheDocument();
  });

  it('says why it could not be checked', async () => {
    answer(async () => Promise.reject({ message: 'This preview is too old. Refresh it.' }));
    render(<BlastRadiusSection previewId="p1" />);
    expect(await screen.findByText(/Could not be checked: This preview is too old/)).toBeInTheDocument();
  });

  it('shows nothing for a change that stays within the object', async () => {
    answer(async () => null);
    const { container } = render(<BlastRadiusSection previewId="p1" />);
    await expect.poll(() => container.textContent).toBe('');
  });

  it('never shows the answer for an older preview', async () => {
    const answers = new Map<string, (radius: BlastRadius) => void>();
    answer((id) => new Promise((resolve) => answers.set(id, resolve)));
    const view = render(<BlastRadiusSection previewId="p1" />);
    view.rerender(<BlastRadiusSection previewId="p2" />);
    answers.get('p2')!({ ...empty, facts: ['New.'] });
    expect(await screen.findByText('New.')).toBeInTheDocument();
    answers.get('p1')!({ ...empty, facts: ['Old.'] });
    await Promise.resolve();
    expect(screen.queryByText('Old.')).not.toBeInTheDocument();
  });
});
