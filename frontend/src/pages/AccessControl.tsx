import { useState } from 'react';
import { motion, AnimatePresence } from 'framer-motion';
import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query';
import {
  Users,
  Shield,
  Layers,
  FileText,
  Plus,
  Trash2,
  Copy,
  Check,
  X,
  RefreshCw,
} from 'lucide-react';
import { api, CAPABILITIES } from '../api/client';
import type {
  Agent,
  AuditLogQuery,
  CreateAgentRequest,
  CreatePolicyRequest,
  CreateScopeRequest,
  Scope,
} from '../api/client';
import { ErrorBanner } from '../components/ErrorBanner';
import { useRefreshInterval } from '../lib/settings';

type Tab = 'agents' | 'policies' | 'scopes' | 'audit';

const containerVariants = {
  hidden: { opacity: 0 },
  visible: {
    opacity: 1,
    transition: { staggerChildren: 0.05 },
  },
};

const itemVariants = {
  hidden: { opacity: 0, y: 10 },
  visible: { opacity: 1, y: 0 },
};

export function AccessControl() {
  const [activeTab, setActiveTab] = useState<Tab>('agents');
  const [showCreateModal, setShowCreateModal] = useState(false);
  const [copiedToken, setCopiedToken] = useState<string | null>(null);

  const tabs: { id: Tab; label: string; icon: typeof Users }[] = [
    { id: 'agents', label: 'Agents', icon: Users },
    { id: 'policies', label: 'Policies', icon: Shield },
    { id: 'scopes', label: 'Scopes', icon: Layers },
    { id: 'audit', label: 'Audit Log', icon: FileText },
  ];

  const handleCopyToken = async (token: string) => {
    await navigator.clipboard.writeText(token);
    setCopiedToken(token);
    setTimeout(() => setCopiedToken(null), 2000);
  };

  return (
    <div className="access-control">
      <motion.div
        className="access-control-header"
        initial={{ opacity: 0, y: -20 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.5 }}
      >
        <div className="header-content">
          <h1>Access Control</h1>
          <p className="text-secondary">Manage agents, policies, and permissions</p>
        </div>
        {(activeTab === 'agents' || activeTab === 'policies' || activeTab === 'scopes') && (
          <button className="btn btn-primary" onClick={() => setShowCreateModal(true)}>
            <Plus size={16} />
            Create {activeTab === 'agents' ? 'Agent' : activeTab === 'policies' ? 'Policy' : 'Scope'}
          </button>
        )}
      </motion.div>

      <div className="tabs">
        {tabs.map((tab) => (
          <button
            key={tab.id}
            className={`tab ${activeTab === tab.id ? 'active' : ''}`}
            onClick={() => setActiveTab(tab.id)}
          >
            <tab.icon size={16} />
            {tab.label}
          </button>
        ))}
      </div>

      <AnimatePresence mode="wait">
        {activeTab === 'agents' && (
          <AgentsTab key="agents" />
        )}
        {activeTab === 'policies' && <PoliciesTab key="policies" />}
        {activeTab === 'scopes' && <ScopesTab key="scopes" />}
        {activeTab === 'audit' && <AuditTab key="audit" />}
      </AnimatePresence>

      {showCreateModal && (
        <CreateModal
          type={activeTab as 'agents' | 'policies' | 'scopes'}
          onClose={() => setShowCreateModal(false)}
          onCopyToken={handleCopyToken}
          copiedToken={copiedToken}
        />
      )}

      <style>{`
        .access-control {
          display: flex;
          flex-direction: column;
          gap: var(--space-6);
        }

        .audit-filters {
          display: flex;
          flex-wrap: wrap;
          gap: var(--space-2);
          margin-bottom: var(--space-4);
        }

        .audit-filters .input {
          width: auto;
          flex: 1 1 140px;
        }

        .access-control-header {
          display: flex;
          align-items: flex-start;
          justify-content: space-between;
          gap: var(--space-4);
        }

        .header-content h1 {
          margin-bottom: var(--space-2);
        }

        .tabs {
          display: flex;
          gap: var(--space-2);
          border-bottom: 1px solid var(--border-default);
          padding-bottom: var(--space-1);
        }

        .tab {
          display: flex;
          align-items: center;
          gap: var(--space-2);
          padding: var(--space-3) var(--space-4);
          background: transparent;
          border: none;
          border-radius: var(--radius-md) var(--radius-md) 0 0;
          color: var(--text-secondary);
          font-size: 0.875rem;
          font-weight: 500;
          cursor: pointer;
          transition: all var(--transition-fast);
          position: relative;
        }

        .tab:hover {
          color: var(--text-primary);
          background: var(--bg-elevated);
        }

        .tab.active {
          color: var(--accent-primary);
          background: var(--bg-elevated);
        }

        .tab.active::after {
          content: '';
          position: absolute;
          bottom: -1px;
          left: 0;
          right: 0;
          height: 2px;
          background: var(--accent-primary);
        }

        .tab-content {
          display: flex;
          flex-direction: column;
          gap: var(--space-4);
        }

        .item-list {
          display: flex;
          flex-direction: column;
          gap: var(--space-3);
        }

        .item-card {
          display: flex;
          align-items: center;
          justify-content: space-between;
          padding: var(--space-4);
          background: var(--bg-surface);
          border: 1px solid var(--border-default);
          border-radius: var(--radius-md);
          transition: all var(--transition-fast);
        }

        .item-card:hover {
          border-color: var(--border-hover);
          background: var(--bg-elevated);
        }

        .item-info {
          display: flex;
          flex-direction: column;
          gap: var(--space-1);
        }

        .item-name {
          font-weight: 600;
          color: var(--text-primary);
        }

        .item-meta {
          font-size: 0.75rem;
          color: var(--text-muted);
        }

        .item-actions {
          display: flex;
          align-items: center;
          gap: var(--space-2);
        }

        .badge {
          display: inline-flex;
          align-items: center;
          padding: var(--space-1) var(--space-2);
          background: rgba(240, 180, 41, 0.1);
          border-radius: var(--radius-sm);
          font-size: 0.75rem;
          font-weight: 500;
          color: var(--accent-primary);
        }

        .badge-success {
          background: rgba(34, 197, 94, 0.1);
          color: var(--accent-success);
        }

        .badge-danger {
          background: rgba(239, 68, 68, 0.1);
          color: var(--accent-danger);
        }

        .badge-muted {
          background: var(--bg-deep);
          color: var(--text-muted);
        }

        .capabilities {
          display: flex;
          flex-wrap: wrap;
          gap: var(--space-1);
        }

        .empty-state {
          display: flex;
          flex-direction: column;
          align-items: center;
          justify-content: center;
          padding: var(--space-12);
          text-align: center;
          color: var(--text-muted);
        }

        .empty-state svg {
          margin-bottom: var(--space-4);
          opacity: 0.5;
        }

        .modal-overlay {
          position: fixed;
          inset: 0;
          background: rgba(0, 0, 0, 0.7);
          display: flex;
          align-items: center;
          justify-content: center;
          z-index: 1000;
        }

        .modal {
          background: var(--bg-surface);
          border: 1px solid var(--border-default);
          border-radius: var(--radius-lg);
          width: 100%;
          max-width: 480px;
          max-height: 90vh;
          overflow-y: auto;
        }

        .modal-header {
          display: flex;
          align-items: center;
          justify-content: space-between;
          padding: var(--space-4) var(--space-5);
          border-bottom: 1px solid var(--border-default);
        }

        .modal-header h3 {
          margin: 0;
        }

        .modal-body {
          padding: var(--space-5);
          display: flex;
          flex-direction: column;
          gap: var(--space-4);
        }

        .modal-footer {
          display: flex;
          justify-content: flex-end;
          gap: var(--space-3);
          padding: var(--space-4) var(--space-5);
          border-top: 1px solid var(--border-default);
        }

        .form-group {
          display: flex;
          flex-direction: column;
          gap: var(--space-2);
        }

        .form-group label {
          font-size: 0.875rem;
          font-weight: 500;
          color: var(--text-secondary);
        }

        .token-display {
          display: flex;
          align-items: center;
          gap: var(--space-2);
          padding: var(--space-3);
          background: var(--bg-deep);
          border-radius: var(--radius-md);
          font-family: var(--font-mono);
          font-size: 0.875rem;
          word-break: break-all;
        }

        .token-display button {
          flex-shrink: 0;
        }

        .token-display code {
          flex: 1;
          word-break: break-all;
        }

        .rotated-token {
          border-color: var(--accent-primary);
          margin-bottom: var(--space-4);
        }

        .scope-tree {
          display: flex;
          flex-direction: column;
          gap: var(--space-2);
        }

        .scope-item {
          display: flex;
          align-items: center;
          gap: var(--space-3);
          padding: var(--space-3) var(--space-4);
          background: var(--bg-surface);
          border: 1px solid var(--border-default);
          border-radius: var(--radius-md);
        }

        .scope-item.level-1 {
          margin-left: var(--space-6);
        }

        .scope-item.level-2 {
          margin-left: calc(var(--space-6) * 2);
        }

        .scope-icon {
          width: 32px;
          height: 32px;
          background: rgba(240, 180, 41, 0.1);
          border-radius: var(--radius-sm);
          display: flex;
          align-items: center;
          justify-content: center;
          color: var(--accent-primary);
        }

        .audit-entry {
          display: flex;
          align-items: flex-start;
          gap: var(--space-4);
          padding: var(--space-4);
          background: var(--bg-surface);
          border: 1px solid var(--border-default);
          border-radius: var(--radius-md);
        }

        .audit-time {
          font-size: 0.75rem;
          color: var(--text-muted);
          white-space: nowrap;
        }

        .audit-content {
          flex: 1;
          display: flex;
          flex-direction: column;
          gap: var(--space-1);
        }

        .audit-action {
          font-weight: 500;
        }

        .audit-details {
          font-size: 0.875rem;
          color: var(--text-secondary);
        }

        .btn-icon {
          padding: var(--space-2);
          background: transparent;
          border: 1px solid var(--border-default);
          border-radius: var(--radius-sm);
          color: var(--text-secondary);
          cursor: pointer;
          transition: all var(--transition-fast);
        }

        .btn-icon:hover {
          background: var(--bg-elevated);
          color: var(--text-primary);
        }

        .btn-icon.danger:hover {
          background: rgba(239, 68, 68, 0.1);
          color: var(--accent-danger);
          border-color: var(--accent-danger);
        }
      `}</style>
    </div>
  );
}

/** An RFC 3339 time as local date and time; an unreadable value as it is */
function formatTime(value: string): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

function isPast(value: string): boolean {
  const time = new Date(value).getTime();
  return !Number.isNaN(time) && time <= Date.now();
}

function AgentsTab() {
  const queryClient = useQueryClient();
  // The token a rotation just issued: shown once, until dismissed
  const [rotated, setRotated] = useState<{
    name: string;
    token: string;
    expiresAt?: string | null;
  } | null>(null);
  const [copied, setCopied] = useState(false);

  const { data, isLoading, error } = useQuery({
    queryKey: ['agents'],
    queryFn: () => api.listAgents(),
  });

  // A new token for the agent; the old one is refused from now on
  const rotateMutation = useMutation({
    mutationFn: (agent: Agent) => api.rotateAgentToken(agent.id),
    onSuccess: (result, agent) => {
      setCopied(false);
      setRotated({ name: agent.name, token: result.token, expiresAt: result.token_expires_at });
      queryClient.invalidateQueries({ queryKey: ['agents'] });
    },
  });

  const handleRotate = (agent: Agent) => {
    if (
      window.confirm(
        `Issue a new token for "${agent.name}"? Its current token stops working immediately.`,
      )
    ) {
      rotateMutation.mutate(agent);
    }
  };

  const handleCopyRotated = async (token: string) => {
    await navigator.clipboard.writeText(token);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  };

  const deleteMutation = useMutation({
    mutationFn: (id: string) => api.deleteAgent(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['agents'] });
    },
  });

  // Suspend or reactivate: a suspended agent's token is refused until it is active again
  const statusMutation = useMutation({
    mutationFn: ({ id, status }: { id: string; status: 'active' | 'suspended' }) =>
      api.updateAgent(id, { status }),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['agents'] });
    },
  });

  if (isLoading) {
    return <div className="empty-state">Loading agents...</div>;
  }

  if (error) {
    return <ErrorBanner error={error} />;
  }

  const agents = data?.agents ?? [];

  if (agents.length === 0) {
    return (
      <motion.div
        className="empty-state"
        variants={itemVariants}
        initial="hidden"
        animate="visible"
      >
        <Users size={48} />
        <h3>No Agents</h3>
        <p>Create an agent to get started with access control</p>
      </motion.div>
    );
  }

  return (
    <motion.div
      className="tab-content"
      variants={containerVariants}
      initial="hidden"
      animate="visible"
    >
      <ErrorBanner error={statusMutation.error ?? deleteMutation.error ?? rotateMutation.error} />
      {rotated && (
        <div className="item-card rotated-token">
          <div className="item-info">
            <div className="item-name">New token for {rotated.name}</div>
            <div className="item-meta">
              Copy it now: it won&apos;t be shown again.
              {rotated.expiresAt && ` Expires ${formatTime(rotated.expiresAt)}.`}
            </div>
            <div className="token-display">
              <code>{rotated.token}</code>
              <button
                className="btn-icon"
                onClick={() => handleCopyRotated(rotated.token)}
                title={copied ? 'Copied' : 'Copy token'}
              >
                {copied ? <Check size={16} /> : <Copy size={16} />}
              </button>
            </div>
          </div>
          <div className="item-actions">
            <button className="btn-icon" onClick={() => setRotated(null)} title="Dismiss">
              <X size={16} />
            </button>
          </div>
        </div>
      )}
      <div className="item-list">
        {agents.map((agent) => (
          <motion.div key={agent.id} className="item-card" variants={itemVariants}>
            <div className="item-info">
              <div className="item-name">
                {agent.name}
                {agent.status !== 'active' && (
                  <span className="badge badge-danger" style={{ marginLeft: '8px' }}>
                    {agent.status}
                  </span>
                )}
                {agent.token_expires_at && isPast(agent.token_expires_at) && (
                  <span className="badge badge-danger" style={{ marginLeft: '8px' }}>
                    token expired
                  </span>
                )}
              </div>
              <div className="item-meta">
                ID: {agent.id} | Scope: {agent.scope_id}
                {agent.team_id && ` | Team: ${agent.team_id}`}
                {agent.org_id && ` | Org: ${agent.org_id}`}
                {agent.token_expires_at
                  ? ` | Token expires: ${formatTime(agent.token_expires_at)}`
                  : ' | Token does not expire'}
              </div>
              <div className="capabilities">
                {agent.capabilities.map((cap) => (
                  <span key={cap} className="badge badge-muted">{cap}</span>
                ))}
              </div>
            </div>
            <div className="item-actions">
              <button
                className="btn btn-secondary"
                onClick={() =>
                  statusMutation.mutate({
                    id: agent.id,
                    status: agent.status === 'active' ? 'suspended' : 'active',
                  })
                }
                disabled={statusMutation.isPending}
                title={agent.status === 'active' ? 'Refuse this agent\'s token' : 'Accept this agent\'s token again'}
              >
                {agent.status === 'active' ? 'Suspend' : 'Activate'}
              </button>
              <button
                className="btn-icon"
                onClick={() => handleRotate(agent)}
                disabled={rotateMutation.isPending}
                title="Issue a new token (the current one stops working)"
              >
                <RefreshCw size={16} />
              </button>
              <button
                className="btn-icon danger"
                onClick={() => deleteMutation.mutate(agent.id)}
                title="Delete agent"
              >
                <Trash2 size={16} />
              </button>
            </div>
          </motion.div>
        ))}
      </div>
    </motion.div>
  );
}

function PoliciesTab() {
  const queryClient = useQueryClient();

  const { data, isLoading, error } = useQuery({
    queryKey: ['policies'],
    queryFn: () => api.listPolicies(),
  });

  const deleteMutation = useMutation({
    mutationFn: (id: string) => api.deletePolicy(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['policies'] });
    },
  });

  // Disabled policies stay stored but are not enforced
  const enableMutation = useMutation({
    mutationFn: ({ id, enabled }: { id: string; enabled: boolean }) =>
      api.updatePolicy(id, { enabled }),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['policies'] });
    },
  });

  if (isLoading) {
    return <div className="empty-state">Loading policies...</div>;
  }

  if (error) {
    return <ErrorBanner error={error} />;
  }

  const policies = data?.policies ?? [];

  if (policies.length === 0) {
    return (
      <motion.div
        className="empty-state"
        variants={itemVariants}
        initial="hidden"
        animate="visible"
      >
        <Shield size={48} />
        <h3>No Policies</h3>
        <p>Create a policy to define access rules</p>
      </motion.div>
    );
  }

  return (
    <motion.div
      className="tab-content"
      variants={containerVariants}
      initial="hidden"
      animate="visible"
    >
      <ErrorBanner error={enableMutation.error ?? deleteMutation.error} />
      <div className="item-list">
        {policies.map((policy) => (
          <motion.div key={policy.id} className="item-card" variants={itemVariants}>
            <div className="item-info">
              <div className="item-name">
                {policy.name}
                <span className={`badge ${policy.effect === 'allow' ? 'badge-success' : 'badge-danger'}`} style={{ marginLeft: '8px' }}>
                  {policy.effect}
                </span>
                {!policy.enabled && (
                  <span className="badge badge-muted" style={{ marginLeft: '4px' }}>disabled</span>
                )}
              </div>
              <div className="item-meta">{policy.description}</div>
              <div className="capabilities">
                {policy.conditions.map((cond, i) => (
                  <span key={i} className="badge badge-muted">
                    {cond.condition_type}: {cond.value}
                  </span>
                ))}
              </div>
            </div>
            <div className="item-actions">
              <span className="item-meta">Priority: {policy.priority}</span>
              <button
                className="btn btn-secondary"
                onClick={() => enableMutation.mutate({ id: policy.id, enabled: !policy.enabled })}
                disabled={enableMutation.isPending}
              >
                {policy.enabled ? 'Disable' : 'Enable'}
              </button>
              <button
                className="btn-icon danger"
                onClick={() => deleteMutation.mutate(policy.id)}
                title="Delete policy"
              >
                <Trash2 size={16} />
              </button>
            </div>
          </motion.div>
        ))}
      </div>
    </motion.div>
  );
}

function ScopesTab() {
  const queryClient = useQueryClient();

  const { data, isLoading, error } = useQuery({
    queryKey: ['scopes'],
    queryFn: () => api.listScopes(),
  });

  // The server refuses (409) to delete a scope with child scopes, memories or an agent
  const deleteMutation = useMutation({
    mutationFn: (id: string) => api.deleteScope(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['scopes'] });
    },
  });

  if (isLoading) {
    return <div className="empty-state">Loading scopes...</div>;
  }

  if (error) {
    return <ErrorBanner error={error} />;
  }

  const scopes = data?.scopes ?? [];

  // Build tree structure
  const getLevel = (scope: Scope): number => {
    if (scope.scope_type === 'global') return 0;
    if (scope.scope_type === 'org') return 1;
    if (scope.scope_type === 'team') return 2;
    return 3;
  };

  return (
    <motion.div
      className="tab-content"
      variants={containerVariants}
      initial="hidden"
      animate="visible"
    >
      <ErrorBanner error={deleteMutation.error} onDismiss={() => deleteMutation.reset()} />
      <div className="scope-tree">
        {scopes.map((scope) => (
          <motion.div
            key={scope.id}
            className={`scope-item level-${getLevel(scope)}`}
            variants={itemVariants}
          >
            <div className="scope-icon">
              <Layers size={16} />
            </div>
            <div className="item-info" style={{ flex: 1 }}>
              <div className="item-name">
                {scope.name}
                <span className="badge" style={{ marginLeft: '8px' }}>{scope.scope_type}</span>
              </div>
              <div className="item-meta">{scope.description}</div>
            </div>
            <div className="item-actions">
              <span className="item-meta">{scope.agent_count} agents | {scope.memory_count} memories</span>
              {scope.scope_type !== 'global' && (
                <button
                  className="btn-icon danger"
                  onClick={() => deleteMutation.mutate(scope.id)}
                  title="Delete scope"
                >
                  <Trash2 size={16} />
                </button>
              )}
            </div>
          </motion.div>
        ))}
      </div>
    </motion.div>
  );
}

const AUDIT_PAGE_SIZE = 50;

function AuditTab() {
  const refetchInterval = useRefreshInterval();
  const [filters, setFilters] = useState<AuditLogQuery>({});
  const [page, setPage] = useState(1);

  const query: AuditLogQuery = { ...filters, page, per_page: AUDIT_PAGE_SIZE };
  const { data, isLoading, error } = useQuery({
    queryKey: ['audit', query],
    queryFn: () => api.listAuditLogs(query),
    refetchInterval,
  });

  const setFilter = (key: keyof AuditLogQuery, value: string) => {
    setFilters((current) => ({ ...current, [key]: value || undefined }));
    setPage(1);
  };
  const total = data?.total ?? 0;
  const pageCount = Math.max(1, Math.ceil(total / AUDIT_PAGE_SIZE));

  const filterBar = (
    <div className="audit-filters">
      <input
        className="input"
        placeholder="Agent ID"
        value={filters.agent_id ?? ''}
        onChange={(e) => setFilter('agent_id', e.target.value.trim())}
      />
      <select
        className="input"
        value={filters.action ?? ''}
        onChange={(e) => setFilter('action', e.target.value)}
      >
        <option value="">Any action</option>
        {['create', 'read', 'list', 'update', 'delete', 'query', 'promote'].map((action) => (
          <option key={action} value={action}>
            {action}
          </option>
        ))}
      </select>
      <select
        className="input"
        value={filters.result ?? ''}
        onChange={(e) => setFilter('result', e.target.value)}
      >
        <option value="">Any result</option>
        <option value="allowed">Allowed</option>
        <option value="denied">Denied</option>
      </select>
      <input
        className="input"
        type="datetime-local"
        title="From"
        onChange={(e) =>
          setFilter('from', e.target.value ? new Date(e.target.value).toISOString() : '')
        }
      />
      <input
        className="input"
        type="datetime-local"
        title="To"
        onChange={(e) =>
          setFilter('to', e.target.value ? new Date(e.target.value).toISOString() : '')
        }
      />
    </div>
  );

  if (isLoading) {
    return <div className="empty-state">Loading audit logs...</div>;
  }

  const entries = data?.entries ?? [];

  if (error || entries.length === 0) {
    return (
      <div className="tab-content">
        {filterBar}
        {error ? (
          <ErrorBanner error={error} />
        ) : (
          <motion.div
            className="empty-state"
            variants={itemVariants}
            initial="hidden"
            animate="visible"
          >
            <FileText size={48} />
            <h3>No Audit Logs</h3>
            <p>Changes and denied requests appear here</p>
          </motion.div>
        )}
      </div>
    );
  }

  return (
    <motion.div
      className="tab-content"
      variants={containerVariants}
      initial="hidden"
      animate="visible"
    >
      {filterBar}
      <div className="item-list">
        {entries.map((entry) => (
          <motion.div key={entry.id} className="audit-entry" variants={itemVariants}>
            <div className="audit-time">
              {new Date(entry.timestamp).toLocaleString()}
            </div>
            <div className="audit-content">
              <div className="audit-action">
                <span className="badge badge-muted">{entry.action}</span>
                <span style={{ margin: '0 8px' }}>{entry.resource_type}</span>
                <span className={`badge ${entry.result === 'allowed' ? 'badge-success' : 'badge-danger'}`}>
                  {entry.result}
                </span>
              </div>
              <div className="audit-details">
                {entry.agent_name} ({entry.agent_id})
                {entry.resource_id && ` on ${entry.resource_id}`}
                {entry.details && <span> - {entry.details}</span>}
              </div>
            </div>
          </motion.div>
        ))}
      </div>
      {total > AUDIT_PAGE_SIZE && (
        <div className="pager">
          <span className="text-muted">
            {total} entries, page {page} of {pageCount}
          </span>
          <div style={{ display: 'flex', gap: '8px' }}>
            <button
              className="btn btn-secondary"
              onClick={() => setPage((p) => Math.max(1, p - 1))}
              disabled={page === 1}
            >
              Previous
            </button>
            <button
              className="btn btn-secondary"
              onClick={() => setPage((p) => p + 1)}
              disabled={page >= pageCount}
            >
              Next
            </button>
          </div>
        </div>
      )}
    </motion.div>
  );
}

function CreateModal({
  type,
  onClose,
  onCopyToken,
  copiedToken,
}: {
  type: 'agents' | 'policies' | 'scopes';
  onClose: () => void;
  onCopyToken: (token: string) => void;
  copiedToken: string | null;
}) {
  const queryClient = useQueryClient();
  const [formData, setFormData] = useState<Record<string, string>>({});
  const [createdToken, setCreatedToken] = useState<string | null>(null);

  const createAgentMutation = useMutation({
    mutationFn: (data: CreateAgentRequest) => api.createAgent(data),
    onSuccess: (result) => {
      queryClient.invalidateQueries({ queryKey: ['agents'] });
      setCreatedToken(result.token);
    },
  });

  const createPolicyMutation = useMutation({
    mutationFn: (data: CreatePolicyRequest) => api.createPolicy(data),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['policies'] });
      onClose();
    },
  });

  const createScopeMutation = useMutation({
    mutationFn: (data: CreateScopeRequest) => api.createScope(data),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['scopes'] });
      onClose();
    },
  });

  const handleSubmit = () => {
    if (type === 'agents') {
      createAgentMutation.mutate({
        name: formData.name || 'New Agent',
        scope_id: formData.scope_id || 'global',
        capabilities: (formData.capabilities || 'read, write')
          .split(',')
          .map((c) => c.trim().toLowerCase())
          .filter(Boolean),
      });
    } else if (type === 'policies') {
      createPolicyMutation.mutate({
        name: formData.name || 'New Policy',
        description: formData.description,
        effect: formData.effect || 'allow',
        conditions: [{ condition_type: 'action', value: formData.action || 'read' }],
        priority: parseInt(formData.priority || '0', 10),
      });
    } else if (type === 'scopes') {
      createScopeMutation.mutate({
        name: formData.name || 'New Scope',
        scope_type: formData.scope_type || 'team',
        parent_id: formData.parent_id || 'global',
        description: formData.description,
      });
    }
  };

  if (createdToken) {
    return (
      <div className="modal-overlay" onClick={onClose}>
        <motion.div
          className="modal"
          initial={{ opacity: 0, scale: 0.95 }}
          animate={{ opacity: 1, scale: 1 }}
          onClick={(e) => e.stopPropagation()}
        >
          <div className="modal-header">
            <h3>Agent Created</h3>
            <button className="btn-icon" onClick={onClose}>
              <X size={16} />
            </button>
          </div>
          <div className="modal-body">
            <p>Your agent has been created. Copy the token below - it won't be shown again!</p>
            <div className="token-display">
              <code style={{ flex: 1 }}>{createdToken}</code>
              <button
                className="btn-icon"
                onClick={() => onCopyToken(createdToken)}
                title={copiedToken === createdToken ? 'Copied' : 'Copy token'}
              >
                {copiedToken === createdToken ? <Check size={16} /> : <Copy size={16} />}
              </button>
            </div>
          </div>
          <div className="modal-footer">
            <button className="btn btn-primary" onClick={onClose}>
              Done
            </button>
          </div>
        </motion.div>
      </div>
    );
  }

  return (
    <div className="modal-overlay" onClick={onClose}>
      <motion.div
        className="modal"
        initial={{ opacity: 0, scale: 0.95 }}
        animate={{ opacity: 1, scale: 1 }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-header">
          <h3>Create {type === 'agents' ? 'Agent' : type === 'policies' ? 'Policy' : 'Scope'}</h3>
          <button className="btn-icon" onClick={onClose}>
            <X size={16} />
          </button>
        </div>
        <div className="modal-body">
          <div className="form-group">
            <label>Name</label>
            <input
              type="text"
              className="input"
              placeholder={`Enter ${type === 'agents' ? 'agent' : type === 'policies' ? 'policy' : 'scope'} name`}
              value={formData.name || ''}
              onChange={(e) => setFormData({ ...formData, name: e.target.value })}
            />
          </div>

          {type === 'agents' && (
            <>
              <div className="form-group">
                <label>Place in scope (team, org or global)</label>
                <input
                  type="text"
                  className="input"
                  placeholder="global"
                  value={formData.scope_id || ''}
                  onChange={(e) => setFormData({ ...formData, scope_id: e.target.value })}
                />
              </div>
              <div className="form-group">
                <label>Capabilities (comma-separated: {CAPABILITIES.join(', ')})</label>
                <input
                  type="text"
                  className="input"
                  placeholder="read, write"
                  value={formData.capabilities || ''}
                  onChange={(e) => setFormData({ ...formData, capabilities: e.target.value })}
                />
              </div>
            </>
          )}

          {type === 'policies' && (
            <>
              <div className="form-group">
                <label>Description</label>
                <input
                  type="text"
                  className="input"
                  placeholder="Policy description"
                  value={formData.description || ''}
                  onChange={(e) => setFormData({ ...formData, description: e.target.value })}
                />
              </div>
              <div className="form-group">
                <label>Effect</label>
                <select
                  className="input"
                  value={formData.effect || 'allow'}
                  onChange={(e) => setFormData({ ...formData, effect: e.target.value })}
                >
                  <option value="allow">Allow</option>
                  <option value="deny">Deny</option>
                </select>
              </div>
              <div className="form-group">
                <label>Action</label>
                <select
                  className="input"
                  value={formData.action || 'read'}
                  onChange={(e) => setFormData({ ...formData, action: e.target.value })}
                >
                  <option value="read">Read</option>
                  <option value="query">Query (list and search)</option>
                  <option value="write">Write (create)</option>
                  <option value="update">Update</option>
                  <option value="delete">Delete</option>
                </select>
              </div>
              <div className="form-group">
                <label>Priority</label>
                <input
                  type="number"
                  className="input"
                  placeholder="0"
                  value={formData.priority || ''}
                  onChange={(e) => setFormData({ ...formData, priority: e.target.value })}
                />
              </div>
            </>
          )}

          {type === 'scopes' && (
            <>
              <div className="form-group">
                <label>Scope Type</label>
                <select
                  className="input"
                  value={formData.scope_type || 'team'}
                  onChange={(e) => setFormData({ ...formData, scope_type: e.target.value })}
                >
                  <option value="org">Organization</option>
                  <option value="team">Team</option>
                  <option value="agent">Agent</option>
                </select>
              </div>
              <div className="form-group">
                <label>Parent Scope ID</label>
                <input
                  type="text"
                  className="input"
                  placeholder="global"
                  value={formData.parent_id || ''}
                  onChange={(e) => setFormData({ ...formData, parent_id: e.target.value })}
                />
              </div>
              <div className="form-group">
                <label>Description</label>
                <input
                  type="text"
                  className="input"
                  placeholder="Scope description"
                  value={formData.description || ''}
                  onChange={(e) => setFormData({ ...formData, description: e.target.value })}
                />
              </div>
            </>
          )}
        </div>
        <ErrorBanner
          error={createAgentMutation.error ?? createPolicyMutation.error ?? createScopeMutation.error}
        />
        <div className="modal-footer">
          <button className="btn btn-secondary" onClick={onClose}>
            Cancel
          </button>
          <button className="btn btn-primary" onClick={handleSubmit}>
            Create
          </button>
        </div>
      </motion.div>
    </div>
  );
}
