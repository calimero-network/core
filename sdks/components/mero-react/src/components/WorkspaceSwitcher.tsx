/**
 * WorkspaceSwitcher: a header menu of the signed-in person's instances of the
 * app (`GET /apps?package=`), each with its name and organization. Picking one
 * goes to `/app/{appId}/w/{appId}` on the same host by default, which serves
 * the frontend of the release that instance runs and keeps the choice in the
 * path, so the person's passkey keeps working and a reload opens the same
 * workspace.
 */

import React, { useEffect, useMemo, useRef, useState } from 'react';
import { workspaceFromPath, workspaceSwitchUrl, type Workspace } from '@calimero-network/mero-js';
import { useMero } from '../context';
import { useWorkspaces } from '../hooks/apps';
import { resolveMeroTheme, themeToCssVars, type MeroTheme } from '../theme';

export interface WorkspaceSwitcherLabels {
  /** The button's text while nothing is open. Default "Workspaces". */
  button?: string;
  /** The menu's heading, for screen readers too. Default "Switch workspace". */
  heading?: string;
  /** While the list loads. Default "Loading workspaces…". */
  loading?: string;
  /** No instance yet. Default "No workspaces yet". */
  empty?: string;
  /** The list could not be read. Default "Couldn't load your workspaces". */
  error?: string;
}

export interface WorkspaceSwitcherProps {
  /** The package whose instances are listed. Default: the page's (`client.package`). */
  package?: string;
  /** The open workspace's app id. Default: the page's `/w/{appId}`. */
  current?: string | null;
  /**
   * Called with the workspace picked. Default: go to `/app/{appId}/w/{appId}`
   * on this host (with the page's `?deployment=`).
   */
  onSwitch?: (workspace: Workspace) => void;
  /** Show each organization's name where the session may read it. Default true. */
  orgNames?: boolean;
  labels?: WorkspaceSwitcherLabels;
  className?: string;
  style?: React.CSSProperties;
  theme?: MeroTheme;
}

const DEFAULT_LABELS: Required<WorkspaceSwitcherLabels> = {
  button: 'Workspaces',
  heading: 'Switch workspace',
  loading: 'Loading workspaces…',
  empty: 'No workspaces yet',
  error: "Couldn't load your workspaces",
};

/** The page's own workspace, from its path. */
function pageWorkspace(): string | null {
  const path = (globalThis as { location?: { pathname?: string } }).location?.pathname;
  return path ? workspaceFromPath(path) : null;
}

function Chevron() {
  return (
    <svg className="mero-workspace-chevron" width="12" height="12" viewBox="0 0 12 12" aria-hidden="true" focusable="false">
      <path d="M3 4.5 6 7.5 9 4.5" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

function Check() {
  return (
    <svg className="mero-workspace-check" width="14" height="14" viewBox="0 0 14 14" aria-hidden="true" focusable="false">
      <path d="M3 7.5 5.75 10 11 4" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

export function WorkspaceSwitcher({
  package: pkg,
  current,
  onSwitch,
  orgNames = true,
  labels,
  className,
  style,
  theme,
}: WorkspaceSwitcherProps) {
  const { client } = useMero();
  const { data: workspaces, loading, error } = useWorkspaces(pkg, { orgNames });
  const [open, setOpen] = useState(false);
  const containerRef = useRef<HTMLDivElement>(null);
  const text = { ...DEFAULT_LABELS, ...labels };
  const themeVars = useMemo(() => (theme ? themeToCssVars(resolveMeroTheme(theme)) : undefined), [theme]);
  const openId = current === undefined ? pageWorkspace() : current;
  const active = workspaces.find((w) => w.appId === openId) ?? null;

  useEffect(() => {
    if (!open) return;
    const close = (event: MouseEvent) => {
      if (containerRef.current && !containerRef.current.contains(event.target as Node)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', close);
    document.addEventListener('keydown', escape);
    return () => {
      document.removeEventListener('mousedown', close);
      document.removeEventListener('keydown', escape);
    };
  }, [open]);

  const pick = (workspace: Workspace) => {
    setOpen(false);
    if (workspace.appId === openId) return;
    if (onSwitch) {
      onSwitch(workspace);
      return;
    }
    const to = workspaceSwitchUrl(workspace.appId, { deployment: client?.deployment ?? null });
    (globalThis as { location?: { assign(url: string): void } }).location?.assign(to);
  };

  const orgLine = (w: Workspace) => w.orgName ?? w.org;

  return (
    <div
      ref={containerRef}
      className={['mero-workspace-switcher', className].filter(Boolean).join(' ')}
      style={{ ...themeVars, ...style }}
    >
      <button
        type="button"
        className="mero-workspace-trigger"
        onClick={() => setOpen((o) => !o)}
        aria-haspopup="menu"
        aria-expanded={open}
        title={active ? `${active.name} · ${orgLine(active)}` : undefined}
      >
        <span className="mero-workspace-text">
          <span className="mero-workspace-name">{active ? active.name : text.button}</span>
          {active && <span className="mero-workspace-org">{orgLine(active)}</span>}
        </span>
        <Chevron />
      </button>
      {open && (
        <div className="mero-workspace-menu" role="menu" aria-label={text.heading}>
          <div className="mero-workspace-heading" aria-hidden="true">
            {text.heading}
          </div>
          {loading && workspaces.length === 0 && <div className="mero-workspace-note">{text.loading}</div>}
          {error && <div className="mero-workspace-note" role="alert">{text.error}</div>}
          {!loading && !error && workspaces.length === 0 && <div className="mero-workspace-note">{text.empty}</div>}
          {workspaces.map((w) => {
            const isActive = w.appId === openId;
            return (
              <button
                key={w.appId}
                type="button"
                role="menuitemradio"
                aria-checked={isActive}
                className={['mero-workspace-item', isActive && 'mero-workspace-item-active'].filter(Boolean).join(' ')}
                onClick={() => pick(w)}
                title={`${w.name} · ${orgLine(w)}`}
              >
                <span className="mero-workspace-text">
                  <span className="mero-workspace-name">{w.name}</span>
                  <span className="mero-workspace-org">{orgLine(w)}</span>
                </span>
                {isActive && <Check />}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

export default WorkspaceSwitcher;
