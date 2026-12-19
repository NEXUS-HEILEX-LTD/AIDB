import { useState, useRef } from 'react';
import { useMutation } from '@tanstack/react-query';
import { motion, AnimatePresence } from 'framer-motion';
import {
  Play,
  History,
  Clock,
  Copy,
  Check,
  Trash2,
  Terminal,
  Zap,
  Database,
} from 'lucide-react';
import { api } from '../api/client';
import type { MemoryObject } from '../api/client';
import { ErrorBanner } from '../components/ErrorBanner';

const KEYWORDS = [
  'SELECT', 'FROM', 'WHERE', 'AND', 'OR', 'NOT', 'LIMIT', 'ORDER', 'BY',
  'ASC', 'DESC', 'LIKE', 'IN', 'BETWEEN', 'IS', 'NULL', 'TRUE', 'FALSE',
  'SCOPE', 'AGENT', 'MODALITY', 'IMPORTANCE', 'CREATED', 'UPDATED',
];

const KEYWORD_SET = new Set(KEYWORDS);

// One token per match: quoted string | number | identifier
const TOKEN_RE = /("(?:\\.|[^"\\])*"?|'(?:\\.|[^'\\])*'?)|(\b\d+(?:\.\d+)?\b)|([A-Za-z_][A-Za-z0-9_]*)/g;

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

/**
 * Render the query as highlighted HTML.
 *
 * The result goes into dangerouslySetInnerHTML, so every piece of the user's text is
 * HTML-escaped and the markup is produced in a single pass. The earlier chain of regex
 * replacements escaped nothing (a pasted query could run script and read the stored token)
 * and re-matched the markup it had just inserted.
 */
function highlightSyntax(text: string): string {
  let out = '';
  let last = 0;
  for (const match of text.matchAll(TOKEN_RE)) {
    const index = match.index ?? 0;
    const [token, str, num, word] = match;
    out += escapeHtml(text.slice(last, index));
    if (str !== undefined) {
      out += `<span class="string">${escapeHtml(token)}</span>`;
    } else if (num !== undefined) {
      out += `<span class="number">${escapeHtml(token)}</span>`;
    } else if (word !== undefined && KEYWORD_SET.has(word.toUpperCase())) {
      out += `<span class="keyword">${escapeHtml(token)}</span>`;
    } else {
      out += escapeHtml(token);
    }
    last = index + token.length;
  }
  return out + escapeHtml(text.slice(last));
}

interface QueryHistoryItem {
  query: string;
  timestamp: Date;
  resultCount: number;
  executionTime: number;
}

export function Query() {
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<MemoryObject[]>([]);
  const [executionTime, setExecutionTime] = useState<number | null>(null);
  const [history, setHistory] = useState<QueryHistoryItem[]>([]);
  const [showHistory, setShowHistory] = useState(false);
  const [copied, setCopied] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const highlightRef = useRef<HTMLDivElement>(null);

  const queryMutation = useMutation({
    mutationFn: async (queryStr: string) => {
      const result = await api.executeQuery(queryStr);
      return result;
    },
    onSuccess: (data) => {
      setResults(data.memories);
      setExecutionTime(data.execution_time_ms);

      // Add to history
      setHistory((prev) => [
        {
          query,
          timestamp: new Date(),
          resultCount: data.memories.length,
          executionTime: data.execution_time_ms,
        },
        ...prev.slice(0, 9),
      ]);
    },
  });

  // Sync scroll between textarea and highlight div
  const handleScroll = () => {
    if (highlightRef.current && textareaRef.current) {
      highlightRef.current.scrollTop = textareaRef.current.scrollTop;
      highlightRef.current.scrollLeft = textareaRef.current.scrollLeft;
    }
  };

  const handleExecute = () => {
    if (query.trim()) {
      // Clear the previous results, so a failed query does not show stale rows
      setResults([]);
      setExecutionTime(null);
      queryMutation.mutate(query);
    }
  };

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      handleExecute();
    }
  };

  const handleCopy = async () => {
    await navigator.clipboard.writeText(query);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  };

  const loadFromHistory = (item: QueryHistoryItem) => {
    setQuery(item.query);
    setShowHistory(false);
  };

  const clearQuery = () => {
    setQuery('');
    setResults([]);
    setExecutionTime(null);
    textareaRef.current?.focus();
  };

  return (
    <div className="query-page">
      {/* Header */}
      <motion.div
        className="page-header"
        initial={{ opacity: 0, y: -20 }}
        animate={{ opacity: 1, y: 0 }}
      >
        <div className="header-content">
          <h1>Query Console</h1>
          <p className="text-secondary">
            Execute MemQL queries against your memory store
          </p>
        </div>
        <button
          className="btn btn-secondary"
          onClick={() => setShowHistory(!showHistory)}
        >
          <History size={18} />
          History ({history.length})
        </button>
      </motion.div>

      <div className="query-container">
        {/* Query Editor */}
        <motion.div
          className="query-editor card"
          initial={{ opacity: 0, y: 20 }}
          animate={{ opacity: 1, y: 0 }}
          transition={{ delay: 0.1 }}
        >
          <div className="editor-header">
            <div className="editor-title">
              <Terminal size={18} />
              <span>MemQL Editor</span>
            </div>
            <div className="editor-actions">
              <button
                className="btn btn-ghost"
                onClick={handleCopy}
                disabled={!query}
              >
                {copied ? <Check size={16} /> : <Copy size={16} />}
              </button>
              <button
                className="btn btn-ghost"
                onClick={clearQuery}
                disabled={!query}
              >
                <Trash2 size={16} />
              </button>
            </div>
          </div>

          <div className="editor-wrapper">
            <div
              ref={highlightRef}
              className="editor-highlight mono"
              dangerouslySetInnerHTML={{ __html: highlightSyntax(query) + '\n' }}
            />
            <textarea
              ref={textareaRef}
              className="editor-textarea mono"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onScroll={handleScroll}
              onKeyDown={handleKeyDown}
              placeholder="SELECT * FROM memories WHERE CONTAINS(content, 'dark mode') LIMIT 10"
              spellCheck={false}
            />
          </div>

          <div className="editor-footer">
            <div className="editor-hint">
              <kbd>⌘</kbd> + <kbd>Enter</kbd> to execute
            </div>
            <button
              className="btn btn-primary execute-btn"
              onClick={handleExecute}
              disabled={!query.trim() || queryMutation.isPending}
            >
              <Play size={18} />
              {queryMutation.isPending ? 'Executing...' : 'Execute'}
            </button>
          </div>
        </motion.div>

        {/* A syntax error or a denied query, as the server reported it */}
        <ErrorBanner error={queryMutation.error} onDismiss={() => queryMutation.reset()} />

        {/* Results */}
        <AnimatePresence mode="wait">
          {(results.length > 0 || queryMutation.isPending || executionTime !== null) && (
            <motion.div
              className="results-section"
              initial={{ opacity: 0, y: 20 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -20 }}
              transition={{ delay: 0.2 }}
            >
              <div className="results-header">
                <div className="results-info">
                  <Zap size={18} className="text-accent" />
                  <span>
                    {results.length} result{results.length !== 1 ? 's' : ''}
                  </span>
                  {executionTime !== null && (
                    <span className="execution-time">
                      <Clock size={14} />
                      {executionTime.toFixed(2)}ms
                    </span>
                  )}
                </div>
              </div>

              {queryMutation.isPending ? (
                <div className="results-loading">
                  <div className="loading-spinner" />
                  <span>Executing query...</span>
                </div>
              ) : results.length === 0 ? (
                <div className="results-empty">
                  <Database size={32} className="text-muted" />
                  <p>No results found</p>
                </div>
              ) : (
                <div className="results-list">
                  {results.map((memory, index) => (
                    <motion.div
                      key={memory.id}
                      className="result-card card"
                      initial={{ opacity: 0, x: -20 }}
                      animate={{ opacity: 1, x: 0 }}
                      transition={{ delay: index * 0.05 }}
                    >
                      <div className="result-header">
                        <code className="result-id">{memory.id.slice(0, 12)}...</code>
                        <div className="result-badges">
                          <span className="badge badge-info">{memory.modality}</span>
                          <span className="badge badge-success">{memory.agent_id}</span>
                        </div>
                      </div>
                      <div className="result-content">{memory.content}</div>
                    </motion.div>
                  ))}
                </div>
              )}
            </motion.div>
          )}
        </AnimatePresence>

        {/* History Panel */}
        <AnimatePresence>
          {showHistory && (
            <motion.div
              className="history-panel card"
              initial={{ opacity: 0, x: 20 }}
              animate={{ opacity: 1, x: 0 }}
              exit={{ opacity: 0, x: 20 }}
            >
              <div className="history-header">
                <h4>Query History</h4>
                <button
                  className="btn btn-ghost"
                  onClick={() => setHistory([])}
                  disabled={history.length === 0}
                >
                  Clear
                </button>
              </div>
              {history.length === 0 ? (
                <div className="history-empty">
                  <History size={24} className="text-muted" />
                  <p className="text-muted">No queries yet</p>
                </div>
              ) : (
                <div className="history-list">
                  {history.map((item, index) => (
                    <motion.div
                      key={index}
                      className="history-item"
                      initial={{ opacity: 0 }}
                      animate={{ opacity: 1 }}
                      transition={{ delay: index * 0.05 }}
                      onClick={() => loadFromHistory(item)}
                    >
                      <div className="history-query mono">
                        {item.query.slice(0, 50)}
                        {item.query.length > 50 && '...'}
                      </div>
                      <div className="history-meta">
                        <span>{item.resultCount} results</span>
                        <span>•</span>
                        <span>{item.executionTime.toFixed(1)}ms</span>
                      </div>
                    </motion.div>
                  ))}
                </div>
              )}
            </motion.div>
          )}
        </AnimatePresence>
      </div>

      <style>{`
        .query-page {
          display: flex;
          flex-direction: column;
          gap: var(--space-6);
          height: calc(100vh - 64px);
        }

        .page-header {
          display: flex;
          align-items: flex-start;
          justify-content: space-between;
          gap: var(--space-4);
          flex-shrink: 0;
        }

        .header-content h1 {
          margin-bottom: var(--space-2);
        }

        .query-container {
          display: flex;
          flex-direction: column;
          gap: var(--space-6);
          flex: 1;
          min-height: 0;
          position: relative;
        }

        .query-editor {
          display: flex;
          flex-direction: column;
          min-height: 250px;
        }

        .editor-header {
          display: flex;
          align-items: center;
          justify-content: space-between;
          padding-bottom: var(--space-3);
          border-bottom: 1px solid var(--border-subtle);
          margin-bottom: var(--space-3);
        }

        .editor-title {
          display: flex;
          align-items: center;
          gap: var(--space-2);
          font-weight: 600;
          color: var(--text-secondary);
        }

        .editor-actions {
          display: flex;
          gap: var(--space-1);
        }

        .editor-wrapper {
          position: relative;
          flex: 1;
          min-height: 120px;
          background: var(--bg-deep);
          border-radius: var(--radius-md);
          overflow: hidden;
        }

        .editor-highlight,
        .editor-textarea {
          position: absolute;
          inset: 0;
          padding: var(--space-4);
          font-size: 0.9375rem;
          line-height: 1.6;
          white-space: pre-wrap;
          word-wrap: break-word;
          overflow: auto;
        }

        .editor-highlight {
          pointer-events: none;
          color: var(--text-primary);
        }

        .editor-highlight .keyword {
          color: var(--accent-primary);
          font-weight: 600;
        }

        .editor-highlight .string {
          color: var(--accent-success);
        }

        .editor-highlight .number {
          color: var(--accent-secondary);
        }

        .editor-textarea {
          background: transparent;
          border: none;
          resize: none;
          color: transparent;
          caret-color: var(--text-primary);
          outline: none;
        }

        .editor-textarea::placeholder {
          color: var(--text-muted);
        }

        .editor-footer {
          display: flex;
          align-items: center;
          justify-content: space-between;
          padding-top: var(--space-3);
          border-top: 1px solid var(--border-subtle);
          margin-top: var(--space-3);
        }

        .editor-hint {
          display: flex;
          align-items: center;
          gap: var(--space-1);
          font-size: 0.75rem;
          color: var(--text-muted);
        }

        .editor-hint kbd {
          background: var(--bg-elevated);
          padding: 2px 6px;
          border-radius: var(--radius-sm);
          font-family: var(--font-mono);
          font-size: 0.7rem;
        }

        .execute-btn {
          min-width: 120px;
        }

        .results-section {
          flex: 1;
          min-height: 200px;
          display: flex;
          flex-direction: column;
          background: var(--bg-surface);
          border: 1px solid var(--border-subtle);
          border-radius: var(--radius-lg);
          overflow: hidden;
        }

        .results-header {
          padding: var(--space-4) var(--space-6);
          border-bottom: 1px solid var(--border-subtle);
          background: var(--bg-deep);
        }

        .results-info {
          display: flex;
          align-items: center;
          gap: var(--space-3);
          font-weight: 500;
        }

        .execution-time {
          display: flex;
          align-items: center;
          gap: var(--space-1);
          color: var(--text-muted);
          font-size: 0.875rem;
          padding-left: var(--space-3);
          border-left: 1px solid var(--border-subtle);
        }

        .results-loading,
        .results-empty {
          display: flex;
          flex-direction: column;
          align-items: center;
          justify-content: center;
          gap: var(--space-3);
          padding: var(--space-8);
          color: var(--text-muted);
        }

        .loading-spinner {
          width: 32px;
          height: 32px;
          border: 3px solid var(--border-subtle);
          border-top-color: var(--accent-primary);
          border-radius: 50%;
          animation: spin 0.8s linear infinite;
        }

        @keyframes spin {
          to { transform: rotate(360deg); }
        }

        .results-list {
          flex: 1;
          overflow-y: auto;
          padding: var(--space-4);
          display: flex;
          flex-direction: column;
          gap: var(--space-3);
        }

        .result-card {
          padding: var(--space-4);
        }

        .result-header {
          display: flex;
          align-items: center;
          justify-content: space-between;
          margin-bottom: var(--space-2);
        }

        .result-id {
          font-size: 0.75rem;
          color: var(--text-muted);
          background: var(--bg-deep);
          padding: 2px 6px;
          border-radius: var(--radius-sm);
        }

        .result-badges {
          display: flex;
          gap: var(--space-2);
        }

        .result-content {
          color: var(--text-secondary);
          font-size: 0.9375rem;
          line-height: 1.5;
        }

        .history-panel {
          position: absolute;
          top: 0;
          right: -280px;
          width: 260px;
          max-height: 100%;
          overflow: hidden;
          display: flex;
          flex-direction: column;
        }

        .history-header {
          display: flex;
          align-items: center;
          justify-content: space-between;
          padding-bottom: var(--space-3);
          border-bottom: 1px solid var(--border-subtle);
          margin-bottom: var(--space-3);
        }

        .history-header h4 {
          margin: 0;
        }

        .history-empty {
          display: flex;
          flex-direction: column;
          align-items: center;
          gap: var(--space-2);
          padding: var(--space-6);
        }

        .history-list {
          display: flex;
          flex-direction: column;
          gap: var(--space-2);
          overflow-y: auto;
        }

        .history-item {
          padding: var(--space-3);
          background: var(--bg-deep);
          border-radius: var(--radius-md);
          cursor: pointer;
          transition: all var(--transition-fast);
        }

        .history-item:hover {
          background: var(--bg-elevated);
        }

        .history-query {
          font-size: 0.8125rem;
          color: var(--text-primary);
          margin-bottom: var(--space-1);
          white-space: nowrap;
          overflow: hidden;
          text-overflow: ellipsis;
        }

        .history-meta {
          display: flex;
          align-items: center;
          gap: var(--space-2);
          font-size: 0.75rem;
          color: var(--text-muted);
        }
      `}</style>
    </div>
  );
}
