import { Fragment, type ReactNode } from 'react';
import type { AiCitation } from '@/types/ipc';

interface AiMarkdownProps {
  markdown: string;
  citations?: AiCitation[];
  onClickCitation?: (citation: AiCitation) => void;
}

// Strip invisible Unicode Tag chars (U+E0000..=U+E007F), BiDi overrides/isolates, and NUL
export function sanitizeAiDisplayText(input: string): string {
  let out = '';
  for (const ch of input) {
    const cp = ch.codePointAt(0) ?? 0;
    if (cp === 0) continue;
    if (cp >= 0xe0000 && cp <= 0xe007f) continue;
    if (
      (cp >= 0x202a && cp <= 0x202e) ||
      (cp >= 0x2066 && cp <= 0x2069) ||
      cp === 0x200e ||
      cp === 0x200f ||
      cp === 0x061c
    ) {
      continue;
    }
    out += ch;
  }
  return out;
}

/**
 * Strict React AST Markdown renderer for untrusted AI output.
 * Security invariants:
 * - ZERO `dangerouslySetInnerHTML`
 * - ZERO `<img>`, `<svg>`, `<iframe>`, `<script>`, or `<a href>` elements
 * - Markdown images `![alt](url)` render strictly as inert text `[image blocked: alt]`
 * - Markdown links `[label](url)` render strictly as inert non-clickable `<span>` text
 *   (blocking `javascript:`, `file://`, and Windows SMB `\\host\share` NTLM leaks)
 * - Raw HTML tags stay escaped as React text nodes.
 */
export function AiMarkdown({ markdown, citations = [], onClickCitation }: AiMarkdownProps) {
  const clean = sanitizeAiDisplayText(markdown);
  const citationMap = new Map<string, AiCitation>();
  for (const c of citations) {
    citationMap.set(c.tag, c);
  }

  const blocks = parseBlocks(clean);

  return (
    <div className="ai-markdown">
      {blocks.map((block, idx) => {
        switch (block.type) {
          case 'heading': {
            const content = renderInline(block.text, citationMap, onClickCitation, `h-${idx}`);
            if (block.level === 1) return <h1 key={idx}>{content}</h1>;
            if (block.level === 2) return <h2 key={idx}>{content}</h2>;
            if (block.level === 3) return <h3 key={idx}>{content}</h3>;
            return <h4 key={idx}>{content}</h4>;
          }
          case 'code':
            return (
              <pre key={idx} data-lang={block.lang || undefined}>
                <code>{block.code}</code>
              </pre>
            );
          case 'blockquote':
            return (
              <blockquote key={idx}>
                {renderInline(block.text, citationMap, onClickCitation, `bq-${idx}`)}
              </blockquote>
            );
          case 'ul':
            return (
              <ul key={idx}>
                {block.items.map((item, ii) => (
                  <li key={ii}>
                    {renderInline(item, citationMap, onClickCitation, `ul-${idx}-${ii}`)}
                  </li>
                ))}
              </ul>
            );
          case 'ol':
            return (
              <ol key={idx}>
                {block.items.map((item, ii) => (
                  <li key={ii}>
                    {renderInline(item, citationMap, onClickCitation, `ol-${idx}-${ii}`)}
                  </li>
                ))}
              </ol>
            );
          case 'table':
            return (
              <table key={idx}>
                <thead>
                  <tr>
                    {block.headers.map((h, hi) => (
                      <th key={hi}>
                        {renderInline(h, citationMap, onClickCitation, `th-${idx}-${hi}`)}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {block.rows.map((row, ri) => (
                    <tr key={ri}>
                      {row.map((cell, ci) => (
                        <td key={ci}>
                          {renderInline(cell, citationMap, onClickCitation, `td-${idx}-${ri}-${ci}`)}
                        </td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            );
          case 'hr':
            return <hr key={idx} />;
          case 'paragraph':
            return (
              <p key={idx}>
                {block.lines.map((line, li) => (
                  <Fragment key={li}>
                    {li > 0 && <br />}
                    {renderInline(line, citationMap, onClickCitation, `p-${idx}-${li}`)}
                  </Fragment>
                ))}
              </p>
            );
        }
      })}
    </div>
  );
}

type BlockNode =
  | { type: 'heading'; level: 1 | 2 | 3 | 4; text: string }
  | { type: 'code'; lang: string; code: string }
  | { type: 'blockquote'; text: string }
  | { type: 'ul'; items: string[] }
  | { type: 'ol'; items: string[] }
  | { type: 'table'; headers: string[]; rows: string[][] }
  | { type: 'hr' }
  | { type: 'paragraph'; lines: string[] };

function splitTableRow(line: string): string[] {
  const trimmed = line.trim().replace(/^\|/, '').replace(/\|$/, '');
  return trimmed.split('|').map((c) => c.trim());
}

function isTableSeparator(line: string): boolean {
  const trimmed = line.trim();
  return /^\|?[\s:-]+(?:\|[\s:-]+)+\|?$/.test(trimmed);
}

function parseBlocks(text: string): BlockNode[] {
  const lines = text.replace(/\r\n/g, '\n').split('\n');
  const blocks: BlockNode[] = [];
  let i = 0;

  while (i < lines.length) {
    const raw = lines[i]!;
    const trimmed = raw.trim();

    if (!trimmed) {
      i += 1;
      continue;
    }

    // Fenced code block
    const fence = /^```([A-Za-z0-9_+-]*)/.exec(trimmed);
    if (fence) {
      const lang = fence[1] ?? '';
      i += 1;
      const codeLines: string[] = [];
      while (i < lines.length && !lines[i]!.trim().startsWith('```')) {
        codeLines.push(lines[i]!);
        i += 1;
      }
      if (i < lines.length) i += 1;
      blocks.push({ type: 'code', lang, code: codeLines.join('\n') });
      continue;
    }

    // Horizontal rule
    if (/^(?:-{3,}|\*{3,}|_{3,})$/.test(trimmed)) {
      blocks.push({ type: 'hr' });
      i += 1;
      continue;
    }

    // Heading (# through ####)
    const heading = /^(#{1,4})\s+(.+)$/.exec(trimmed);
    if (heading) {
      const level = Math.min(4, heading[1]!.length) as 1 | 2 | 3 | 4;
      blocks.push({ type: 'heading', level, text: heading[2]!.trim() });
      i += 1;
      continue;
    }

    // Blockquote
    if (trimmed.startsWith('>')) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i]!.trim().startsWith('>')) {
        quoteLines.push(lines[i]!.trim().replace(/^>\s?/, ''));
        i += 1;
      }
      blocks.push({ type: 'blockquote', text: quoteLines.join(' ') });
      continue;
    }

    // Table
    if (
      trimmed.includes('|') &&
      i + 1 < lines.length &&
      isTableSeparator(lines[i + 1]!)
    ) {
      const headers = splitTableRow(raw);
      i += 2;
      const rows: string[][] = [];
      while (i < lines.length && lines[i]!.trim().includes('|') && !lines[i]!.trim().startsWith('```')) {
        rows.push(splitTableRow(lines[i]!));
        i += 1;
      }
      blocks.push({ type: 'table', headers, rows });
      continue;
    }

    // Unordered list
    if (/^[-*+]\s+/.test(trimmed)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*[-*+]\s+/.test(lines[i]!)) {
        items.push(lines[i]!.trim().replace(/^[-*+]\s+/, ''));
        i += 1;
      }
      blocks.push({ type: 'ul', items });
      continue;
    }

    // Ordered list
    if (/^\d+\.\s+/.test(trimmed)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i]!)) {
        items.push(lines[i]!.trim().replace(/^\d+\.\s+/, ''));
        i += 1;
      }
      blocks.push({ type: 'ol', items });
      continue;
    }

    // Paragraph
    const pLines: string[] = [];
    while (i < lines.length) {
      const cur = lines[i]!;
      const ct = cur.trim();
      if (
        !ct ||
        ct.startsWith('```') ||
        /^#{1,4}\s+/.test(ct) ||
        ct.startsWith('>') ||
        /^[-*+]\s+/.test(ct) ||
        /^\d+\.\s+/.test(ct) ||
        /^(?:-{3,}|\*{3,}|_{3,})$/.test(ct)
      ) {
        break;
      }
      pLines.push(cur);
      i += 1;
    }
    if (pLines.length > 0) {
      blocks.push({ type: 'paragraph', lines: pLines });
    }
  }

  return blocks;
}

// Inline tokenizer: images (blocked), links (inert), inline code, bold, italic, strikethrough, and verified citation tags
const INLINE_RE =
  /(!\[[^\]]*\]\([^)]*\))|(\[[^\]]+\]\([^)]*\))|(`[^`\n]+`)|(\*\*[^*\n]+\*\*)|(~~[^~\n]+~~)|(\*[^*\n]+\*)|(\[(?:(?:Log\s+)?L\d+(?:\s*(?:-|\.\.)\s*L?\d+)?|YAML\s+[^\]]+|Event:\s*[^\]]+|(?:Pod|Node|Deployment|ReplicaSet|StatefulSet|DaemonSet|Job|CronJob|Service|Ingress|ConfigMap|Secret|PersistentVolumeClaim|Role|ClusterRole|RoleBinding|ClusterRoleBinding|ServiceAccount|NetworkPolicy)\/[A-Za-z0-9._-]+)\])/g;

function renderInline(
  text: string,
  citationMap: Map<string, AiCitation>,
  onClickCitation: ((citation: AiCitation) => void) | undefined,
  keyPrefix: string,
): ReactNode[] {
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let tokenIdx = 0;
  INLINE_RE.lastIndex = 0;

  let match: RegExpExecArray | null;
  while ((match = INLINE_RE.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(text.slice(lastIndex, match.index));
    }
    const full = match[0]!;
    const key = `${keyPrefix}-${tokenIdx++}`;

    if (match[1]) {
      // Blocked Markdown image (prevents zero-click tracking pixels / exfiltration)
      const altMatch = /^!\[([^\]]*)\]/.exec(full);
      const alt = altMatch?.[1]?.trim() || 'external image';
      nodes.push(
        <span key={key} className="ai-markdown-inert-link" title="Remote images are blocked in AI output">
          [image blocked: {alt}]
        </span>,
      );
    } else if (match[2]) {
      // Inert non-clickable link (prevents javascript:, file://, and SMB \\host\share NTLM leaks)
      const linkMatch = /^\[([^\]]+)\]\(([^)]*)\)$/.exec(full);
      const label = linkMatch?.[1] ?? full;
      const rawUrl = (linkMatch?.[2] ?? '').trim();
      const lowerUrl = rawUrl.toLowerCase();
      const blockedScheme =
        lowerUrl.startsWith('javascript:') ||
        lowerUrl.startsWith('vbscript:') ||
        lowerUrl.startsWith('data:') ||
        lowerUrl.startsWith('file:') ||
        rawUrl.startsWith('\\\\');
      nodes.push(
        <span
          key={key}
          className="ai-markdown-inert-link"
          title={blockedScheme ? 'Unsafe link blocked' : `Inert link: ${rawUrl}`}
        >
          {blockedScheme ? `${label} [blocked link]` : `${label} (${rawUrl})`}
        </span>,
      );
    } else if (match[3]) {
      nodes.push(<code key={key}>{full.slice(1, -1)}</code>);
    } else if (match[4]) {
      nodes.push(<strong key={key}>{full.slice(2, -2)}</strong>);
    } else if (match[5]) {
      nodes.push(<del key={key}>{full.slice(2, -2)}</del>);
    } else if (match[6]) {
      nodes.push(<em key={key}>{full.slice(1, -1)}</em>);
    } else if (match[7]) {
      const cite = citationMap.get(full);
      if (cite && cite.verified && onClickCitation) {
        nodes.push(
          <button
            key={key}
            type="button"
            className="ai-citation-chip"
            title={`Jump to verified evidence: ${cite.targetLabel}`}
            onClick={() => onClickCitation(cite)}
          >
            {full}
          </button>,
        );
      } else if (cite && !cite.verified) {
        nodes.push(
          <span
            key={key}
            className="ai-citation-chip unverified"
            title="Unverified citation (not matched in sent prompt context)"
          >
            {full} (unverified)
          </span>,
        );
      } else {
        nodes.push(<code key={key}>{full}</code>);
      }
    }

    lastIndex = match.index + full.length;
  }

  if (lastIndex < text.length) {
    nodes.push(text.slice(lastIndex));
  }
  return nodes;
}
