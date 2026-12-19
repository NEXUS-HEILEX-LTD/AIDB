import { useEffect, useState } from 'react';
import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query';
import { motion, AnimatePresence } from 'framer-motion';
import {
  Search,
  Plus,
  Trash2,
  X,
  Database,
  Clock,
  User,
  Layers,
  ChevronLeft,
  ChevronRight,
} from 'lucide-react';
import { api } from '../api/client';
import type { MemoryObject, CreateMemoryRequest } from '../api/client';
import { ErrorBanner } from '../components/ErrorBanner';

const PAGE_SIZE = 50;

const EMPTY_MEMORY: CreateMemoryRequest = {
  scope_id: 'global',
  content: '',
};

const containerVariants = {
  hidden: { opacity: 0 },
  visible: {
    opacity: 1,
    transition: { staggerChildren: 0.05 },
  },
};

const itemVariants = {
  hidden: { opacity: 0, x: -20 },
  visible: { opacity: 1, x: 0 },
};

export function Memories() {
  const queryClient = useQueryClient();
  const [searchTerm, setSearchTerm] = useState('');
  const [search, setSearch] = useState('');
  const [page, setPage] = useState(0);
  const [selectedMemory, setSelectedMemory] = useState<MemoryObject | null>(null);
  const [isCreateModalOpen, setIsCreateModalOpen] = useState(false);
  const [newMemory, setNewMemory] = useState<CreateMemoryRequest>(EMPTY_MEMORY);

  // Search on the server, a moment after typing stops, from the first page
  useEffect(() => {
    const timer = setTimeout(() => {
      setSearch(searchTerm.trim());
      setPage(0);
    }, 300);
    return () => clearTimeout(timer);
  }, [searchTerm]);

  const { data, isLoading, error } = useQuery({
    queryKey: ['memories', search, page],
    queryFn: () =>
      api.listMemories({ limit: PAGE_SIZE, offset: page * PAGE_SIZE, text: search }),
  });

  // Scopes to suggest when creating a memory (needs an admin token; optional)
  const { data: scopeData } = useQuery({
    queryKey: ['scopes'],
    queryFn: () => api.listScopes(),
    retry: false,
  });

  const createMutation = useMutation({
    mutationFn: (data: CreateMemoryRequest) => api.createMemory(data),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['memories'] });
      setIsCreateModalOpen(false);
      setNewMemory(EMPTY_MEMORY);
    },
  });

  const deleteMutation = useMutation({
    mutationFn: (id: string) => api.deleteMemory(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['memories'] });
      setSelectedMemory(null);
    },
  });

  const memories = data?.memories ?? [];
  const total = data?.total ?? 0;
  const pageCount = Math.max(1, Math.ceil(total / PAGE_SIZE));
  const firstShown = total === 0 ? 0 : page * PAGE_SIZE + 1;
  const lastShown = page * PAGE_SIZE + memories.length;

  const openCreate = () => {
    createMutation.reset();
    setIsCreateModalOpen(true);
  };

  const openDetails = (memory: MemoryObject) => {
    deleteMutation.reset();
    setSelectedMemory(memory);
  };

  const formatDate = (date: string) => {
    return new Date(date).toLocaleString('en-US', {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    });
  };

  return (
    <div className="memories-page">
      {/* Header */}
      <motion.div
        className="page-header"
        initial={{ opacity: 0, y: -20 }}
        animate={{ opacity: 1, y: 0 }}
      >
        <div className="header-content">
          <h1>Memory Browser</h1>
          <p className="text-secondary">
            Browse, search, and manage stored memories
          </p>
        </div>
        <button
          className="btn btn-primary"
          onClick={openCreate}
        >
          <Plus size={18} />
          Create Memory
        </button>
      </motion.div>

      {/* Search Bar */}
      <motion.div
        className="search-container"
        initial={{ opacity: 0, y: 20 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ delay: 0.1 }}
      >
        <div className="search-input-wrapper">
          <Search size={20} className="search-icon" />
          <input
            type="text"
            className="input search-input"
            placeholder="Search memory content..."
            value={searchTerm}
            onChange={(e) => setSearchTerm(e.target.value)}
          />
          {searchTerm && (
            <button
              className="search-clear"
              onClick={() => setSearchTerm('')}
            >
              <X size={16} />
            </button>
          )}
        </div>
        <div className="search-stats">
          <span className="text-muted">
            {total} {total === 1 ? 'memory' : 'memories'}
          </span>
        </div>
      </motion.div>

      <ErrorBanner error={error} />

      {/* Memory List */}
      <motion.div
        className="memories-container"
        variants={containerVariants}
        initial="hidden"
        animate="visible"
      >
        {isLoading ? (
          <div className="loading-state">
            {[...Array(5)].map((_, i) => (
              <div key={i} className="memory-skeleton skeleton" />
            ))}
          </div>
        ) : memories.length === 0 ? (
          <div className="empty-state">
            <div className="empty-illustration">
              <div className="empty-orbit">
                <div className="empty-planet" />
                <div className="empty-satellite" />
              </div>
              <Database size={56} />
            </div>
            <h3>{searchTerm ? 'No matches found' : 'No memories yet'}</h3>
            <p className="text-secondary">
              {searchTerm
                ? 'Try adjusting your search terms or clear the filter'
                : 'Memories are the building blocks of AI cognition. Create your first one to get started.'}
            </p>
            {!searchTerm && (
              <button
                className="btn btn-primary empty-cta"
                onClick={openCreate}
              >
                <Plus size={18} />
                Create First Memory
              </button>
            )}
          </div>
        ) : (
          <div className="memories-list">
            {memories.map((memory) => (
              <motion.div
                key={memory.id}
                className="memory-card card"
                variants={itemVariants}
                whileHover={{ scale: 1.01 }}
                onClick={() => openDetails(memory)}
              >
                <div className="memory-header">
                  <div className="memory-id mono">
                    {memory.id.slice(0, 8)}...
                  </div>
                  <div className="memory-badges">
                    <span className="badge badge-info">{memory.modality}</span>
                    <span className="badge badge-warning" title="Relevance (falls with age)">
                      {Math.round((memory.decay_score ?? 0) * 100)}%
                    </span>
                  </div>
                </div>
                <div className="memory-content">
                  {memory.content.length > 150
                    ? `${memory.content.slice(0, 150)}...`
                    : memory.content}
                </div>
                <div className="memory-footer">
                  <div className="memory-meta">
                    <span className="meta-item">
                      <User size={14} />
                      {memory.agent_id}
                    </span>
                    <span className="meta-item">
                      <Layers size={14} />
                      {memory.scope_id}
                    </span>
                    <span className="meta-item">
                      <Clock size={14} />
                      {formatDate(memory.created_at)}
                    </span>
                  </div>
                </div>
              </motion.div>
            ))}
          </div>
        )}
      </motion.div>

      {total > PAGE_SIZE && (
        <div className="pager">
          <span className="text-muted">
            {firstShown}–{lastShown} of {total}
          </span>
          <div style={{ display: 'flex', gap: '8px' }}>
            <button
              className="btn btn-secondary"
              onClick={() => setPage((p) => Math.max(0, p - 1))}
              disabled={page === 0}
            >
              <ChevronLeft size={16} />
              Previous
            </button>
            <span className="text-muted" style={{ alignSelf: 'center' }}>
              Page {page + 1} of {pageCount}
            </span>
            <button
              className="btn btn-secondary"
              onClick={() => setPage((p) => p + 1)}
              disabled={page + 1 >= pageCount}
            >
              Next
              <ChevronRight size={16} />
            </button>
          </div>
        </div>
      )}

      {/* Memory Detail Modal */}
      <AnimatePresence>
        {selectedMemory && (
          <motion.div
            className="modal-overlay"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            onClick={() => setSelectedMemory(null)}
          >
            <motion.div
              className="modal"
              initial={{ opacity: 0, scale: 0.95, y: 20 }}
              animate={{ opacity: 1, scale: 1, y: 0 }}
              exit={{ opacity: 0, scale: 0.95, y: 20 }}
              onClick={(e) => e.stopPropagation()}
            >
              <div className="modal-header">
                <h3>Memory Details</h3>
                <button
                  className="modal-close"
                  onClick={() => setSelectedMemory(null)}
                >
                  <X size={20} />
                </button>
              </div>
              <div className="modal-body">
                <div className="detail-grid">
                  <div className="detail-item">
                    <label>ID</label>
                    <code>{selectedMemory.id}</code>
                  </div>
                  <div className="detail-item">
                    <label>Agent</label>
                    <span>{selectedMemory.agent_id}</span>
                  </div>
                  <div className="detail-item">
                    <label>Scope</label>
                    <span>{selectedMemory.scope_id}</span>
                  </div>
                  <div className="detail-item">
                    <label>Modality</label>
                    <span className="badge badge-info">{selectedMemory.modality}</span>
                  </div>
                  <div className="detail-item">
                    <label>Relevance</label>
                    <div className="importance-bar">
                      <div
                        className="importance-fill"
                        style={{ width: `${(selectedMemory.decay_score ?? 0) * 100}%` }}
                      />
                      <span>{Math.round((selectedMemory.decay_score ?? 0) * 100)}%</span>
                    </div>
                  </div>
                  {selectedMemory.expires_at && (
                    <div className="detail-item">
                      <label>Expires</label>
                      <span>{new Date(selectedMemory.expires_at).toLocaleString()}</span>
                    </div>
                  )}
                  <div className="detail-item">
                    <label>Created</label>
                    <span>{new Date(selectedMemory.created_at).toLocaleString()}</span>
                  </div>
                </div>
                <div className="detail-content">
                  <label>Content</label>
                  <pre>{selectedMemory.content}</pre>
                </div>
                <ErrorBanner error={deleteMutation.error} />
              </div>
              <div className="modal-footer">
                <button
                  className="btn btn-secondary"
                  onClick={() => setSelectedMemory(null)}
                >
                  Close
                </button>
                <button
                  className="btn btn-danger"
                  onClick={() => deleteMutation.mutate(selectedMemory.id)}
                  disabled={deleteMutation.isPending}
                >
                  <Trash2 size={16} />
                  {deleteMutation.isPending ? 'Deleting...' : 'Delete'}
                </button>
              </div>
            </motion.div>
          </motion.div>
        )}
      </AnimatePresence>

      {/* Create Memory Modal */}
      <AnimatePresence>
        {isCreateModalOpen && (
          <motion.div
            className="modal-overlay"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            onClick={() => setIsCreateModalOpen(false)}
          >
            <motion.div
              className="modal"
              initial={{ opacity: 0, scale: 0.95, y: 20 }}
              animate={{ opacity: 1, scale: 1, y: 0 }}
              exit={{ opacity: 0, scale: 0.95, y: 20 }}
              onClick={(e) => e.stopPropagation()}
            >
              <div className="modal-header">
                <h3>Create Memory</h3>
                <button
                  className="modal-close"
                  onClick={() => setIsCreateModalOpen(false)}
                >
                  <X size={20} />
                </button>
              </div>
              <div className="modal-body">
                <div className="form-group">
                  <label>Scope ID</label>
                  <input
                    type="text"
                    className="input"
                    placeholder="global"
                    list="memory-scope-options"
                    value={newMemory.scope_id}
                    onChange={(e) =>
                      setNewMemory({ ...newMemory, scope_id: e.target.value })
                    }
                  />
                  <datalist id="memory-scope-options">
                    {(scopeData?.scopes ?? []).map((scope) => (
                      <option key={scope.id} value={scope.id}>
                        {scope.name} ({scope.scope_type})
                      </option>
                    ))}
                  </datalist>
                  <p className="text-muted" style={{ fontSize: '12px', marginTop: '6px' }}>
                    Stored as the signed-in agent. Agents write their own scopes; global needs
                    an admin token.
                  </p>
                </div>
                <div className="form-group">
                  <label>Content</label>
                  <textarea
                    className="input textarea"
                    placeholder="Memory content..."
                    rows={4}
                    value={newMemory.content}
                    onChange={(e) =>
                      setNewMemory({ ...newMemory, content: e.target.value })
                    }
                  />
                </div>
                <ErrorBanner error={createMutation.error} />
              </div>
              <div className="modal-footer">
                <button
                  className="btn btn-secondary"
                  onClick={() => setIsCreateModalOpen(false)}
                >
                  Cancel
                </button>
                <button
                  className="btn btn-primary"
                  onClick={() => createMutation.mutate(newMemory)}
                  disabled={!newMemory.scope_id.trim() || !newMemory.content || createMutation.isPending}
                >
                  <Plus size={16} />
                  {createMutation.isPending ? 'Creating...' : 'Create Memory'}
                </button>
              </div>
            </motion.div>
          </motion.div>
        )}
      </AnimatePresence>

      <style>{`
        .memories-page {
          display: flex;
          flex-direction: column;
          gap: var(--space-6);
        }

        .page-header {
          display: flex;
          align-items: flex-start;
          justify-content: space-between;
          gap: var(--space-4);
        }

        .header-content h1 {
          margin-bottom: var(--space-2);
        }

        .search-container {
          display: flex;
          align-items: center;
          gap: var(--space-4);
        }

        .search-input-wrapper {
          flex: 1;
          position: relative;
          max-width: 500px;
        }

        .search-icon {
          position: absolute;
          left: var(--space-4);
          top: 50%;
          transform: translateY(-50%);
          color: var(--text-muted);
        }

        .search-input {
          padding-left: calc(var(--space-4) + 28px);
          padding-right: var(--space-10);
        }

        .search-clear {
          position: absolute;
          right: var(--space-3);
          top: 50%;
          transform: translateY(-50%);
          background: none;
          border: none;
          color: var(--text-muted);
          cursor: pointer;
          padding: var(--space-1);
          border-radius: var(--radius-sm);
        }

        .search-clear:hover {
          color: var(--text-primary);
          background: var(--bg-elevated);
        }

        .memories-list {
          display: flex;
          flex-direction: column;
          gap: var(--space-4);
        }

        .memory-card {
          cursor: pointer;
          transition: all var(--transition-fast);
        }

        .memory-card:hover {
          border-color: var(--accent-primary);
        }

        .memory-header {
          display: flex;
          align-items: center;
          justify-content: space-between;
          margin-bottom: var(--space-3);
        }

        .memory-id {
          font-size: 0.75rem;
          color: var(--text-muted);
          background: var(--bg-deep);
          padding: var(--space-1) var(--space-2);
          border-radius: var(--radius-sm);
        }

        .memory-badges {
          display: flex;
          gap: var(--space-2);
        }

        .memory-content {
          color: var(--text-secondary);
          font-size: 0.9375rem;
          line-height: 1.6;
          margin-bottom: var(--space-4);
        }

        .memory-footer {
          border-top: 1px solid var(--border-subtle);
          padding-top: var(--space-3);
        }

        .memory-meta {
          display: flex;
          gap: var(--space-4);
          flex-wrap: wrap;
        }

        .meta-item {
          display: flex;
          align-items: center;
          gap: var(--space-1);
          font-size: 0.8125rem;
          color: var(--text-muted);
        }

        .loading-state {
          display: flex;
          flex-direction: column;
          gap: var(--space-4);
        }

        .memory-skeleton {
          height: 140px;
          border-radius: var(--radius-lg);
        }

        .empty-state {
          display: flex;
          flex-direction: column;
          align-items: center;
          justify-content: center;
          padding: var(--space-12);
          text-align: center;
        }

        .empty-state h3 {
          margin-top: var(--space-6);
          margin-bottom: var(--space-2);
        }

        .empty-illustration {
          position: relative;
          width: 120px;
          height: 120px;
          display: flex;
          align-items: center;
          justify-content: center;
          color: var(--accent-primary);
        }

        .empty-orbit {
          position: absolute;
          inset: 0;
          border: 2px dashed var(--border-subtle);
          border-radius: 50%;
          animation: orbit-rotate 20s linear infinite;
        }

        .empty-planet {
          position: absolute;
          top: 10px;
          left: 50%;
          transform: translateX(-50%);
          width: 12px;
          height: 12px;
          background: var(--accent-secondary);
          border-radius: 50%;
          box-shadow: 0 0 12px var(--accent-secondary);
        }

        .empty-satellite {
          position: absolute;
          bottom: 20px;
          right: 10px;
          width: 8px;
          height: 8px;
          background: var(--accent-warning);
          border-radius: 50%;
          box-shadow: 0 0 8px var(--accent-warning);
        }

        @keyframes orbit-rotate {
          from { transform: rotate(0deg); }
          to { transform: rotate(360deg); }
        }

        .empty-cta {
          margin-top: var(--space-6);
        }

        /* Modal styles */
        .modal-overlay {
          position: fixed;
          inset: 0;
          background: rgba(0, 0, 0, 0.7);
          display: flex;
          align-items: center;
          justify-content: center;
          z-index: 1000;
          padding: var(--space-4);
        }

        .modal {
          background: var(--bg-surface);
          border: 1px solid var(--border-default);
          border-radius: var(--radius-xl);
          width: 100%;
          max-width: 560px;
          max-height: 90vh;
          overflow: hidden;
          display: flex;
          flex-direction: column;
        }

        .modal-header {
          display: flex;
          align-items: center;
          justify-content: space-between;
          padding: var(--space-5) var(--space-6);
          border-bottom: 1px solid var(--border-subtle);
        }

        .modal-close {
          background: none;
          border: none;
          color: var(--text-muted);
          cursor: pointer;
          padding: var(--space-2);
          border-radius: var(--radius-sm);
        }

        .modal-close:hover {
          color: var(--text-primary);
          background: var(--bg-elevated);
        }

        .modal-body {
          padding: var(--space-6);
          overflow-y: auto;
          flex: 1;
        }

        .modal-footer {
          display: flex;
          justify-content: flex-end;
          gap: var(--space-3);
          padding: var(--space-4) var(--space-6);
          border-top: 1px solid var(--border-subtle);
        }

        .detail-grid {
          display: grid;
          grid-template-columns: repeat(2, 1fr);
          gap: var(--space-4);
          margin-bottom: var(--space-6);
        }

        .detail-item {
          display: flex;
          flex-direction: column;
          gap: var(--space-1);
        }

        .detail-item label {
          font-size: 0.75rem;
          font-weight: 600;
          text-transform: uppercase;
          letter-spacing: 0.05em;
          color: var(--text-muted);
        }

        .detail-item code {
          font-size: 0.75rem;
          background: var(--bg-deep);
          padding: var(--space-1) var(--space-2);
          border-radius: var(--radius-sm);
          word-break: break-all;
        }

        .importance-bar {
          display: flex;
          align-items: center;
          gap: var(--space-2);
          background: var(--bg-deep);
          border-radius: var(--radius-sm);
          height: 24px;
          padding: 0 var(--space-2);
          position: relative;
          overflow: hidden;
        }

        .importance-fill {
          position: absolute;
          left: 0;
          top: 0;
          bottom: 0;
          background: linear-gradient(90deg, var(--accent-primary), var(--accent-warning));
          opacity: 0.3;
        }

        .importance-bar span {
          position: relative;
          z-index: 1;
          font-size: 0.75rem;
          font-weight: 600;
        }

        .detail-content {
          display: flex;
          flex-direction: column;
          gap: var(--space-2);
        }

        .detail-content label {
          font-size: 0.75rem;
          font-weight: 600;
          text-transform: uppercase;
          letter-spacing: 0.05em;
          color: var(--text-muted);
        }

        .detail-content pre {
          background: var(--bg-deep);
          padding: var(--space-4);
          border-radius: var(--radius-md);
          font-size: 0.875rem;
          white-space: pre-wrap;
          word-break: break-word;
          max-height: 200px;
          overflow-y: auto;
        }

        .form-group {
          margin-bottom: var(--space-4);
        }

        .form-group label {
          display: block;
          font-size: 0.875rem;
          font-weight: 500;
          margin-bottom: var(--space-2);
          color: var(--text-secondary);
        }

        .textarea {
          resize: vertical;
          min-height: 100px;
        }

        .form-row {
          display: grid;
          grid-template-columns: 1fr 1fr;
          gap: var(--space-4);
        }

        .range-input {
          width: 100%;
          height: 6px;
          border-radius: 3px;
          background: var(--bg-deep);
          outline: none;
          cursor: pointer;
          -webkit-appearance: none;
        }

        .range-input::-webkit-slider-thumb {
          -webkit-appearance: none;
          width: 18px;
          height: 18px;
          border-radius: 50%;
          background: var(--accent-primary);
          cursor: pointer;
          box-shadow: 0 2px 6px rgba(240, 180, 41, 0.4);
        }

        .btn-danger {
          background: rgba(248, 113, 113, 0.15);
          color: var(--accent-danger);
          border-color: transparent;
        }

        .btn-danger:hover {
          background: rgba(248, 113, 113, 0.25);
        }
      `}</style>
    </div>
  );
}
