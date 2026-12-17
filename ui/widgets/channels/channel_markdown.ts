/**
 * @fileoverview Channel-domain mention/tag parser and thin adapters around the
 * Store-free `@imp/components` rich Markdown and attachment primitives.
 */

import {
  renderPostAttachments as renderComponentAttachments,
  renderPostMarkdown,
} from '@imp/components';
import {channelsHost} from './types';

function I() {
  return channelsHost();
}

function stripCodeAndUrls(text: string): string {
  return String(text || '')
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/`[^`\n]*`/g, ' ')
    .replace(/\]\([^)\s]+\)/g, '] ')
    .replace(/https?:\/\/[^\s<>)]+/gi, ' ');
}

export function parseMentionsAndTags(
  text: string,
  activeChannel: string,
  st: StoreState,
  normalizeChannelName: (raw: string) => string,
  isValidChannelName: (name: string) => boolean,
  structuralTags: Set<string>,
): { mentions: string[]; tags: string[] } {
  const clean = stripCodeAndUrls(text);
  const agentIds = new Set(
    (st.agents || []).map((a) => String(a.id || '').trim()).filter(Boolean),
  );
  const roleSet = new Set<string>(['lead', 'reviewer', 'worker', 'chat']);
  for (const a of st.agents || []) {
    const r = I().agentRole(a);
    if (r) roleSet.add(r);
  }

  const mentions: string[] = [];
  const seenM = new Set<string>();
  const mRe = /(?:^|[^\w.])@([a-zA-Z0-9][a-zA-Z0-9_.:-]*)/g;
  let m: RegExpExecArray | null;
  while ((m = mRe.exec(clean)) !== null) {
    const tok = m[1].replace(/[.,;:!?]+$/, '');
    if (!tok) continue;
    let handle = '';
    if (tok.startsWith('role:')) {
      const r = tok.slice(5);
      if (r && !r.includes('://')) handle = `role:${r}`;
    } else if (tok.startsWith('agent:')) {
      const a = tok.slice(6);
      if (a && !a.includes('://')) handle = `agent:${a}`;
    } else if (agentIds.has(tok)) {
      handle = `agent:${tok}`;
    } else if (roleSet.has(tok)) {
      handle = `role:${tok}`;
    } else if (!tok.includes('://')) {
      handle = `agent:${tok}`;
    }
    if (handle && !seenM.has(handle)) {
      seenM.add(handle);
      mentions.push(handle);
    }
  }

  const tags: string[] = [];
  const seenT = new Set<string>();
  const addTag = (raw: string): void => {
    const norm = normalizeChannelName(raw);
    if (isValidChannelName(norm) && !structuralTags.has(norm) && !seenT.has(norm)) {
      seenT.add(norm);
      tags.push(norm);
    }
  };
  addTag(activeChannel);
  const tRe = /(?:^|[^\w])#([a-zA-Z0-9][a-zA-Z0-9_.:/-]*)/g;
  let t: RegExpExecArray | null;
  while ((t = tRe.exec(clean)) !== null) {
    addTag(t[1]);
  }
  return { mentions, tags };
}

function openAuxTarget(detail: { artifactId?: string; blobSha?: string }): void {
  const fn = I().openAux;
  if (typeof fn === 'function') {
    void fn(detail);
    return;
  }
  window.dispatchEvent(new CustomEvent('imp:aux-open', { detail }));
}

function stripUiContextFooter(raw: string): string {
  return String(raw || '').replace(/(?:\r?\n)*\s*\[ui_context:[^\]]*\]\s*$/gi, '').trimEnd();
}

export function renderRichPostBody(
  text: string,
  normalizeChannelName: (raw: string) => string,
  onSelectChannel: (ch: string) => void,
  onSelectAgent?: (agent: string) => void,
): HTMLElement {
  return renderPostMarkdown(stripUiContextFooter(text), {
    normalizeChannel: normalizeChannelName,
    onChannelClick: (ch) => onSelectChannel(ch),
    onMentionClick: onSelectAgent ? (mention) => onSelectAgent(mention) : undefined,
    onAuxClick: (artifactId) => openAuxTarget({ artifactId }),
    onBlobClick: (blobSha) => openAuxTarget({ blobSha }),
  });
}

/** Render attachment thumbnails and file chips for a channel or thread post. */
export function renderPostAttachments(attachments: readonly SlackAttachment[]): HTMLElement | null {
  if (!attachments.length) return null;
  return renderComponentAttachments(
    attachments.map((att) => ({
      id: att.id,
      filename: att.filename,
      url: att.url,
      mimeType: att.mime_type,
      isImage: att.is_image,
    })),
  );
}
