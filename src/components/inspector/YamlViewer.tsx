import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Check, Copy, Edit3, Eye } from 'lucide-react';

interface YamlViewerProps {
  yaml: string;
  writeModeActive: boolean;
  onPreviewApplyYaml: (editedYaml: string) => void;
}

// Requires whitespace or EOL after ':' so URLs (https://...) and image tags (nginx:1.27) are never treated as keys
const YAML_KV_RE = /^(\s*(?:-\s+)?)("(?:\\.|[^"])*"|'(?:''|[^'])*'|[A-Za-z0-9_.\-/]+)(:(?:\s+|$))(.*)$/;
const YAML_SCALAR_NUM_BOOL_RE = /^(true|false|null|~|-?\d+(?:\.\d+)?)$/i;

function highlightText(text: string, query: string): ReactNode {
  if (!query) return text;
  const lower = text.toLowerCase();
  const qLower = query.toLowerCase();
  const out: ReactNode[] = [];
  let cursor = 0;
  let idx = lower.indexOf(qLower, cursor);
  let k = 0;
  while (idx !== -1) {
    if (idx > cursor) out.push(text.slice(cursor, idx));
    out.push(
      <mark key={k++} className="log-mark">
        {text.slice(idx, idx + query.length)}
      </mark>,
    );
    cursor = idx + query.length;
    idx = lower.indexOf(qLower, cursor);
  }
  if (cursor < text.length) out.push(text.slice(cursor));
  return out;
}

interface ParsedYamlLine {
  raw: string;
  inBlockScalar: boolean;
}

function parseYamlLines(yaml: string): ParsedYamlLine[] {
  const rawLines = yaml.split('\n');
  const result: ParsedYamlLine[] = [];
  let blockIndent: number | null = null;

  for (const raw of rawLines) {
    const trimmed = raw.trim();
    const indent = raw.length - raw.trimStart().length;
    if (blockIndent !== null) {
      if (trimmed.length === 0 || indent > blockIndent) {
        result.push({ raw, inBlockScalar: true });
        continue;
      }
      blockIndent = null;
    }

    result.push({ raw, inBlockScalar: false });
    const kv = YAML_KV_RE.exec(raw);
    if (kv) {
      const val = (kv[4] ?? '').trim();
      if (/^[|>][+-]?\d*$/.test(val)) {
        blockIndent = indent;
      }
    }
  }
  return result;
}

function renderYamlTokens(parsed: ParsedYamlLine, query: string): ReactNode {
  const line = parsed.raw;
  // When search query spans across ':' (e.g. "kind: Pod"), highlight the full line so <mark> never splits across tokens
  if (query && query.includes(':') && line.toLowerCase().includes(query.toLowerCase())) {
    return highlightText(line, query);
  }
  if (parsed.inBlockScalar) {
    return <span className="yaml-str">{highlightText(line, query)}</span>;
  }
  const trimmed = line.trimStart();
  if (trimmed.startsWith('#')) {
    return <span className="yaml-comment">{highlightText(line, query)}</span>;
  }
  const m = YAML_KV_RE.exec(line);
  if (!m) {
    return highlightText(line, query);
  }
  const [, indent, key, colonSep, rest] = m;
  const rawRest = rest ?? '';
  // Split optional trailing inline comment (only when preceded by whitespace and not inside quotes)
  let valuePart = rawRest;
  let commentPart = '';
  const trimmedVal = rawRest.trimStart();
  if (!trimmedVal.startsWith('"') && !trimmedVal.startsWith("'")) {
    const commentIdx = rawRest.indexOf(' #');
    if (commentIdx >= 0) {
      valuePart = rawRest.slice(0, commentIdx);
      commentPart = rawRest.slice(commentIdx);
    }
  }
  const valTrim = valuePart.trim();
  let valueNode: ReactNode = highlightText(valuePart, query);
  if (valTrim.length > 0 && !/^[|>][+-]?\d*$/.test(valTrim)) {
    const cls = YAML_SCALAR_NUM_BOOL_RE.test(valTrim) ? 'yaml-num' : 'yaml-str';
    valueNode = <span className={cls}>{highlightText(valuePart, query)}</span>;
  }
  return (
    <>
      <span>{indent}</span>
      <span className="yaml-key">{highlightText(key ?? '', query)}</span>
      <span>{colonSep}</span>
      {valueNode}
      {commentPart && <span className="yaml-comment">{highlightText(commentPart, query)}</span>}
    </>
  );
}

export function YamlViewer({ yaml, writeModeActive, onPreviewApplyYaml }: YamlViewerProps) {
  const [search, setSearch] = useState('');
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(yaml);
  const [copied, setCopied] = useState(false);
  const searchInputRef = useRef<HTMLInputElement>(null);

  // Sync draft and exit edit mode whenever live YAML updates (e.g. after apply or refresh)
  useEffect(() => {
    setDraft(yaml);
    setEditing(false);
  }, [yaml]);

  // Support Ctrl+F inside YamlViewer to focus manifest search directly
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') {
        const active = document.activeElement as HTMLElement | null;
        if (active?.closest('.inspector-pane') || document.querySelector('.workspace-body.inspector-focused')) {
          if (!editing) {
            e.preventDefault();
            searchInputRef.current?.focus();
            searchInputRef.current?.select();
          }
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [editing]);

  const parsedLines = useMemo(() => parseYamlLines(yaml), [yaml]);
  const query = search.trim();
  const qLower = query.toLowerCase();

  const matchCount = useMemo(() => {
    if (!qLower) return 0;
    return parsedLines.filter((line) => line.raw.toLowerCase().includes(qLower)).length;
  }, [parsedLines, qLower]);

  const handleCopy = () => {
    void navigator.clipboard?.writeText(editing ? draft : yaml);
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1500);
  };

  const toggleEdit = () => {
    if (!editing) {
      setDraft(yaml);
      setEditing(true);
    } else {
      setEditing(false);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 8, height: '100%' }}>
      <div className="toolbar-row">
        {!editing ? (
          <>
            <input
              ref={searchInputRef}
              type="search"
              className="input"
              style={{ flex: 1 }}
              aria-label="Search YAML manifest"
              placeholder="Find in YAML (Ctrl+F)..."
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
            {query && (
              <span className="status-pill stale tabular">
                {matchCount} match{matchCount === 1 ? '' : 'es'}
              </span>
            )}
          </>
        ) : (
          <span style={{ flex: 1, fontSize: '0.8rem', color: 'var(--isakoso-ink-muted)' }}>
            Editing manifest draft (dry-run previewed before apply)
          </span>
        )}
        <button type="button" className="btn" onClick={handleCopy}>
          {copied ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
          {copied ? 'Copied' : 'Copy'}
        </button>
        <button
          type="button"
          className="btn"
          disabled={!writeModeActive && !editing}
          title={!writeModeActive ? 'Enable Write Mode to edit YAML' : undefined}
          onClick={toggleEdit}
        >
          {editing ? <Eye size={14} aria-hidden="true" /> : <Edit3 size={14} aria-hidden="true" />}
          {editing ? 'View' : 'Edit YAML'}
        </button>
      </div>

      {editing ? (
        <>
          <textarea
            aria-label="YAML manifest editor"
            className="code-box"
            style={{ flex: 1, minHeight: 280, width: '100%', resize: 'vertical' }}
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
          />
          <div className="toolbar-row" style={{ justifyContent: 'flex-end' }}>
            <button type="button" className="btn" onClick={() => setEditing(false)}>
              Cancel edit
            </button>
            <button
              type="button"
              className="btn btn-primary"
              disabled={!writeModeActive || draft === yaml}
              title={!writeModeActive ? 'Enable Write Mode to apply YAML changes' : undefined}
              onClick={() => onPreviewApplyYaml(draft)}
            >
              Preview YAML apply
            </button>
          </div>
        </>
      ) : (
        <div className="code-box" style={{ flex: 1, margin: 0, minHeight: 240 }}>
          {parsedLines.map((parsed, i) => {
            const isMatch = Boolean(qLower && parsed.raw.toLowerCase().includes(qLower));
            return (
              <div key={i} className={`yaml-line${isMatch ? ' match' : ''}`}>
                <span className="yaml-lineno" aria-hidden="true">
                  {i + 1}
                </span>
                <span>{renderYamlTokens(parsed, query)}</span>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
