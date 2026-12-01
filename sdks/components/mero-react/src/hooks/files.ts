/**
 * An app's files (`/apps/{app}/files`): the only bytes an app holds. Every hook
 * takes the app (default: the provider's). A file has no delete: it goes once
 * nothing in the app refers to it.
 */

import { useCallback, useEffect, useState } from 'react';
import type { FileData, FileInfo } from '@calimero-network/mero-js';
import { useAppId, useClientAction, useResource, useSignedInClient, type MutationOptions } from './internal';

export interface FileHookOptions {
  appId?: string | null;
}

export interface UseFileUrlOptions extends FileHookOptions {
  /** The object URL's type (default: none). */
  mimeType?: string;
}

/**
 * Upload bytes, a `Blob` or a `File` (`CalimeroClient.uploadFile`: one request up to
 * 16 MiB, a session of parts past it); resolves the file's `{ id, size, sha256, ... }`.
 */
export function useUploadFile(options: FileHookOptions & MutationOptions = {}) {
  const id = useAppId(options.appId);
  const { withClient, ...state } = useClientAction(options);
  const upload = useCallback(
    (data: FileData) =>
      withClient(async (c): Promise<FileInfo> => {
        if (!id) throw new Error('No app to store the file in.');
        return c.uploadFile(id, data);
      }),
    [withClient, id],
  );
  return { upload, ...state };
}

/** A file's size, SHA-256 and content type. */
export function useFileInfo(fileId?: string | null, options: FileHookOptions = {}) {
  const client = useSignedInClient();
  const id = useAppId(options.appId);
  return useResource<FileInfo | null>(
    client && id && fileId ? () => client.apps.fileInfo({ app: id, id: fileId }) : null,
    null,
    [client, id, fileId],
  );
}

/** The app's files. */
export function useFiles(appId?: string | null) {
  const client = useSignedInClient();
  const id = useAppId(appId);
  return useResource<FileInfo[]>(
    client && id ? async () => (await client.apps.filesList({ app: id })).files as FileInfo[] : null,
    [],
    [client, id],
  );
}

/**
 * An object URL for a file, for an `<img>` or a download link. The bytes are
 * exported over the sealed channel and checked against the file's id, so a plain
 * URL to the node would not work. Revoked when the file changes or the component
 * unmounts.
 */
export function useFileUrl(fileId?: string | null, options: UseFileUrlOptions = {}) {
  const client = useSignedInClient();
  const id = useAppId(options.appId);
  const { mimeType } = options;
  const bytes = useResource<Uint8Array | null>(
    client && id && fileId ? () => client.exportFile(id, fileId) : null,
    null,
    [client, id, fileId],
  );
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    if (!bytes.data || typeof URL.createObjectURL !== 'function') {
      setUrl(null);
      return;
    }
    const made = URL.createObjectURL(new Blob([bytes.data as BlobPart], mimeType ? { type: mimeType } : undefined));
    setUrl(made);
    return () => URL.revokeObjectURL(made);
  }, [bytes.data, mimeType]);
  return { url, loading: bytes.loading, error: bytes.error, failure: bytes.failure, refetch: bytes.refetch };
}
