// @vitest-environment jsdom
import { act, useLayoutEffect, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import type { Editor } from '@tiptap/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { RichTextEditor } from '../src';

// A keystroke is its own browser task, so it can land after React commits a
// `value` and before React runs that commit's effects. `onCommit` runs exactly
// there, which makes the race happen every time.
let onCommit: (value: string) => void;
let setValue: (value: string) => void;
let parentValue: string;
let container: HTMLDivElement;
let root: Root;

function Composer() {
  const [value, set] = useState('');
  setValue = set;
  parentValue = value;
  useLayoutEffect(() => onCommit(value), [value]);
  return <RichTextEditor value={value} onChange={set} />;
}

const editor = (): Editor =>
  (container.querySelector('.ProseMirror') as unknown as { editor: Editor }).editor;
const type = (text: string): void => {
  editor().view.dispatch(editor().state.tr.insertText(text));
};

describe('RichTextEditor controlled by its own onChange', () => {
  beforeEach(async () => {
    (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
    onCommit = () => {};
    container = document.body.appendChild(document.createElement('div'));
    root = createRoot(container);
    await act(async () => root.render(<Composer />));
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  it('keeps letters typed right after a mention is picked', async () => {
    await act(async () => type('@bo'));
    await act(async () => setValue('<p>@Bob </p>'));
    onCommit = (value) => {
      if (value === '<p>@Bob </p>') type('c');
    };
    await act(async () => type(' '));
    for (const letter of 'an you look') await act(async () => type(letter));

    expect(editor().getText()).toBe('@Bob can you look');
    expect(parentValue).toBe('<p>@Bob can you look</p>');
  });

  it('keeps the caret where the person is typing', async () => {
    await act(async () => type('ad'));
    await act(async () => editor().commands.setTextSelection(2));
    onCommit = (value) => {
      if (value === '<p>abd</p>') type('c');
    };
    await act(async () => type('b'));
    await act(async () => type('.'));

    expect(editor().getText()).toBe('abc.d');
  });

  it('does not bring back a letter deleted before React rendered it', async () => {
    await act(async () => type('ab'));
    await act(async () => {
      type('c');
      editor().commands.deleteRange({ from: 3, to: 4 });
    });

    expect(editor().getText()).toBe('ab');
    expect(parentValue).toBe('<p>ab</p>');
  });

  it('still takes a value the parent sets', async () => {
    await act(async () => type('sent'));
    await act(async () => setValue(''));
    expect(editor().getText()).toBe('');
    await act(async () => setValue('<p>a draft</p>'));
    expect(editor().getText()).toBe('a draft');
  });

  it('reports the same text again after the parent cleared it', async () => {
    await act(async () => type('ok'));
    await act(async () => setValue(''));
    await act(async () => type('ok'));
    expect(parentValue).toBe('<p>ok</p>');
  });

  it('keeps text typed before the cleanup of an emptied editor runs', async () => {
    await act(async () => {
      type('ok');
      editor().commands.setContent('');
      type('hi');
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(editor().getText()).toBe('hi');
    expect(parentValue).toBe('<p>hi</p>');
  });
});
