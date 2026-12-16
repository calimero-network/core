import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { CalimeroClient, Workspace } from '@calimero-network/mero-js';
import { WorkspaceSwitcher } from '../components';
import { MockMeroProvider } from '../test-utils/MockMeroProvider';

const ws = (appId: string, name: string, org: string, orgName?: string): Workspace =>
  ({ appId, name, org, ...(orgName ? { orgName } : {}), deployment: 'dep-1', app: {} }) as Workspace;

const LIST = [ws('app-1', 'My notes', 'org-1', 'Notes · Ana'), ws('app-2', 'Team notes', 'org-2')];

function clientWith(list: Workspace[]) {
  return { deployment: 'dep-1', package: 'com.example.notes', workspaces: vi.fn(async () => list) } as unknown as CalimeroClient & {
    workspaces: ReturnType<typeof vi.fn>;
  };
}

afterEach(() => vi.unstubAllGlobals());

describe('WorkspaceSwitcher', () => {
  it("lists the package's instances with each one's name and organization, the open one checked", async () => {
    const client = clientWith(LIST);
    render(
      <MockMeroProvider isAuthenticated client={client}>
        <WorkspaceSwitcher current="app-1" />
      </MockMeroProvider>,
    );
    await waitFor(() => expect(screen.getByRole('button', { name: /My notes/ })).toBeTruthy());
    expect(client.workspaces).toHaveBeenCalledWith(undefined, { orgNames: true });
    fireEvent.click(screen.getByRole('button', { name: /My notes/ }));
    const items = screen.getAllByRole('menuitemradio');
    expect(items.map((i) => [i.textContent, i.getAttribute('aria-checked')])).toEqual([
      ['My notesNotes · Ana', 'true'],
      ['Team notesorg-2', 'false'],
    ]);
  });

  it('switches through /app/{appId}/w/{appId} on the same host by default', async () => {
    const assign = vi.fn();
    vi.stubGlobal('location', { pathname: '/1.0.0/w/app-1', assign });
    render(
      <MockMeroProvider isAuthenticated client={clientWith(LIST)}>
        <WorkspaceSwitcher />
      </MockMeroProvider>,
    );
    await waitFor(() => expect(screen.getByRole('button', { name: /My notes/ })).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: /My notes/ }));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitemradio', { name: /Team notes/ }));
    });
    expect(assign).toHaveBeenCalledWith('/app/app-2/w/app-2?deployment=dep-1');
  });

  it('hands the pick to onSwitch, and says when there is nothing to list', async () => {
    const onSwitch = vi.fn();
    const { unmount } = render(
      <MockMeroProvider isAuthenticated client={clientWith(LIST)}>
        <WorkspaceSwitcher current={null} onSwitch={onSwitch} package="com.example.notes" />
      </MockMeroProvider>,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Workspaces' }));
    await waitFor(() => expect(screen.getAllByRole('menuitemradio')).toHaveLength(2));
    fireEvent.click(screen.getByRole('menuitemradio', { name: /Team notes/ }));
    expect(onSwitch).toHaveBeenCalledWith(LIST[1]);
    unmount();

    render(
      <MockMeroProvider isAuthenticated client={clientWith([])}>
        <WorkspaceSwitcher current={null} />
      </MockMeroProvider>,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Workspaces' }));
    await waitFor(() => expect(screen.getByText('No workspaces yet')).toBeTruthy());
  });
});
