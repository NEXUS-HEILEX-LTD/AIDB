import { useState, useEffect } from 'react';
import { motion } from 'framer-motion';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Server,
  Database,
  Shield,
  Moon,
  Sun,
  Monitor,
  RefreshCw,
  Save,
  Check,
  Trash2,
  Download,
  Upload,
  Info,
  KeyRound,
} from 'lucide-react';
import { api, getApiToken, setApiToken } from '../api/client';
import { DEFAULT_SETTINGS, loadSettings, saveSettings } from '../lib/settings';
import type { AppSettings, ThemeMode } from '../lib/settings';

const containerVariants = {
  hidden: { opacity: 0 },
  visible: {
    opacity: 1,
    transition: { staggerChildren: 0.1 },
  },
};

const itemVariants = {
  hidden: { opacity: 0, y: 20 },
  visible: { opacity: 1, y: 0 },
};

export function Settings() {
  const queryClient = useQueryClient();
  // Theme and refresh settings apply as soon as they change; the API endpoint on Save
  const [settings, setSettings] = useState<AppSettings>(loadSettings);
  const [endpointDraft, setEndpointDraft] = useState(settings.apiEndpoint);
  const [saved, setSaved] = useState(false);
  const [tokenInput, setTokenInput] = useState('');
  const [hasToken, setHasToken] = useState(() => getApiToken() !== '');

  const {
    data: identity,
    error: identityError,
    refetch: refetchIdentity,
  } = useQuery({
    queryKey: ['whoami', hasToken],
    queryFn: () => api.whoami(),
    enabled: hasToken,
    retry: false,
  });

  const handleSaveToken = () => {
    setApiToken(tokenInput.trim());
    setTokenInput('');
    setHasToken(tokenInput.trim() !== '');
    // Everything fetched without (or with another) token is stale now
    queryClient.invalidateQueries();
    refetchIdentity();
  };

  const handleClearToken = () => {
    setApiToken('');
    setHasToken(false);
    queryClient.invalidateQueries();
  };

  const refetchInterval = settings.autoRefresh ? settings.refreshInterval : false;
  const { data: health } = useQuery({
    queryKey: ['health'],
    queryFn: () => api.getHealth(),
    refetchInterval,
  });

  const { data: metrics } = useQuery({
    queryKey: ['metrics'],
    queryFn: () => api.getMetrics(),
  });

  useEffect(() => {
    saveSettings(settings);
  }, [settings]);

  const handleSave = () => {
    const apiEndpoint = endpointDraft.trim().replace(/\/+$/, '');
    setEndpointDraft(apiEndpoint);
    setSettings({ ...settings, apiEndpoint });
    // Everything loaded so far came from the previous endpoint
    queryClient.invalidateQueries();
    setSaved(true);
    setTimeout(() => setSaved(false), 2000);
  };

  const handleExportSettings = () => {
    const data = JSON.stringify(settings, null, 2);
    const blob = new Blob([data], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = 'aidb-settings.json';
    a.click();
    URL.revokeObjectURL(url);
  };

  const handleImportSettings = (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;

    const reader = new FileReader();
    reader.onload = (event) => {
      try {
        const imported = { ...DEFAULT_SETTINGS, ...JSON.parse(event.target?.result as string) };
        setSettings(imported);
        setEndpointDraft(imported.apiEndpoint);
      } catch {
        alert('Invalid settings file');
      }
    };
    reader.readAsText(file);
  };

  const handleClearCache = () => {
    queryClient.clear();
    localStorage.removeItem('aidb-query-history');
  };

  const themeOptions: { value: ThemeMode; icon: typeof Sun; label: string }[] = [
    { value: 'dark', icon: Moon, label: 'Dark' },
    { value: 'light', icon: Sun, label: 'Light' },
    { value: 'system', icon: Monitor, label: 'System' },
  ];

  return (
    <div className="settings">
      <motion.div
        className="settings-header"
        initial={{ opacity: 0, y: -20 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.5 }}
      >
        <div className="header-content">
          <h1>Settings</h1>
          <p className="text-secondary">Configure your AIDB dashboard</p>
        </div>
        <button
          className={`btn ${saved ? 'btn-success' : 'btn-primary'}`}
          onClick={handleSave}
        >
          {saved ? <Check size={16} /> : <Save size={16} />}
          {saved ? 'Saved' : 'Save Changes'}
        </button>
      </motion.div>

      <motion.div
        className="settings-grid"
        variants={containerVariants}
        initial="hidden"
        animate="visible"
      >
        {/* Appearance */}
        <motion.section className="settings-section card" variants={itemVariants}>
          <div className="section-header">
            <div className="section-icon">
              <Moon size={20} />
            </div>
            <div>
              <h3>Appearance</h3>
              <p className="text-secondary">Customize the look and feel</p>
            </div>
          </div>

          <div className="setting-group">
            <label className="setting-label">Theme</label>
            <div className="theme-selector">
              {themeOptions.map((option) => (
                <button
                  key={option.value}
                  className={`theme-option ${settings.theme === option.value ? 'active' : ''}`}
                  onClick={() => setSettings({ ...settings, theme: option.value })}
                >
                  <option.icon size={18} />
                  <span>{option.label}</span>
                </button>
              ))}
            </div>
          </div>
        </motion.section>

        {/* Connection */}
        <motion.section className="settings-section card" variants={itemVariants}>
          <div className="section-header">
            <div className="section-icon">
              <Server size={20} />
            </div>
            <div>
              <h3>Connection</h3>
              <p className="text-secondary">API server configuration</p>
            </div>
          </div>

          <div className="setting-group">
            <label className="setting-label">API Endpoint</label>
            <input
              type="text"
              className="input input-mono"
              value={endpointDraft}
              onChange={(e) => setEndpointDraft(e.target.value)}
              placeholder="Same origin as this page"
            />
            <p className="text-muted" style={{ fontSize: '12px', marginTop: '6px' }}>
              Leave empty when the server serves this UI. Another origin, such as
              http://localhost:8080, must allow this page in AIDB_CORS_ORIGINS. Applied on Save.
            </p>
          </div>

          <div className="connection-status">
            <div className={`status-indicator ${health?.status === 'healthy' ? 'success' : 'error'}`}>
              <div className={`status-dot ${health?.status === 'healthy' ? 'status-dot-success' : 'status-dot-danger'}`} />
              <span>{health?.status === 'healthy' ? 'Connected' : 'Disconnected'}</span>
            </div>
            {health && (
              <span className="text-muted mono">v{health.version}</span>
            )}
          </div>
        </motion.section>

        {/* Authentication */}
        <motion.section className="settings-section card" variants={itemVariants}>
          <div className="section-header">
            <div className="section-icon">
              <KeyRound size={20} />
            </div>
            <div>
              <h3>Authentication</h3>
              <p className="text-secondary">Token sent as Authorization: Bearer on every API call</p>
            </div>
          </div>

          <div className="setting-group">
            <label className="setting-label">Admin or agent token</label>
            <input
              type="password"
              className="input input-mono"
              value={tokenInput}
              onChange={(e) => setTokenInput(e.target.value)}
              placeholder={hasToken ? 'A token is saved in this tab' : 'tok_...'}
              autoComplete="off"
            />
            <p className="text-muted" style={{ fontSize: '12px', marginTop: '6px' }}>
              The server prints an admin token the first time it starts, or uses AIDB_ADMIN_TOKEN.
              The token stays in this browser tab and is forgotten when the tab closes.
            </p>
          </div>

          <div className="data-actions">
            <button className="btn btn-primary" onClick={handleSaveToken} disabled={!tokenInput.trim()}>
              <Save size={16} />
              Save Token
            </button>
            {hasToken && (
              <button className="btn btn-ghost text-danger" onClick={handleClearToken}>
                <Trash2 size={16} />
                Sign Out
              </button>
            )}
          </div>

          <div className="connection-status">
            {!hasToken && <span className="text-muted">Not signed in</span>}
            {hasToken && identity && (
              <div className="status-indicator success">
                <div className="status-dot status-dot-success" />
                <span>
                  Signed in as {identity.name}
                  {identity.is_admin ? ' (admin)' : ''}
                </span>
              </div>
            )}
            {hasToken && identityError && (
              <div className="status-indicator error">
                <div className="status-dot status-dot-danger" />
                <span>{identityError.message}</span>
              </div>
            )}
          </div>
        </motion.section>

        {/* Auto Refresh */}
        <motion.section className="settings-section card" variants={itemVariants}>
          <div className="section-header">
            <div className="section-icon">
              <RefreshCw size={20} />
            </div>
            <div>
              <h3>Data Refresh</h3>
              <p className="text-secondary">Configure automatic data updates</p>
            </div>
          </div>

          <div className="setting-group">
            <div className="setting-row">
              <label className="setting-label">Auto Refresh</label>
              <button
                className={`toggle ${settings.autoRefresh ? 'active' : ''}`}
                onClick={() => setSettings({ ...settings, autoRefresh: !settings.autoRefresh })}
              >
                <div className="toggle-thumb" />
              </button>
            </div>
          </div>

          <div className="setting-group">
            <label className="setting-label">Refresh Interval</label>
            <select
              className="input"
              value={settings.refreshInterval}
              onChange={(e) => setSettings({ ...settings, refreshInterval: Number(e.target.value) })}
              disabled={!settings.autoRefresh}
            >
              <option value={1000}>1 second</option>
              <option value={3000}>3 seconds</option>
              <option value={5000}>5 seconds</option>
              <option value={10000}>10 seconds</option>
              <option value={30000}>30 seconds</option>
              <option value={60000}>1 minute</option>
            </select>
          </div>
        </motion.section>

        {/* Database Info */}
        <motion.section className="settings-section card" variants={itemVariants}>
          <div className="section-header">
            <div className="section-icon">
              <Database size={20} />
            </div>
            <div>
              <h3>Database Info</h3>
              <p className="text-secondary">Current database statistics</p>
            </div>
          </div>

          <div className="db-stats">
            <div className="db-stat">
              <span className="db-stat-label">Memory Objects</span>
              <span className="db-stat-value mono">{metrics?.memory_objects ?? '-'}</span>
            </div>
            <div className="db-stat">
              <span className="db-stat-label">Total Queries</span>
              <span className="db-stat-value mono">{metrics?.queries_total ?? '-'}</span>
            </div>
            <div className="db-stat">
              <span className="db-stat-label">HTTP Requests</span>
              <span className="db-stat-value mono">{metrics?.requests_total ?? '-'}</span>
            </div>
            <div className="db-stat">
              <span className="db-stat-label">Storage Engine</span>
              <span className="db-stat-value mono">RocksDB</span>
            </div>
          </div>
        </motion.section>

        {/* Data Management */}
        <motion.section className="settings-section card" variants={itemVariants}>
          <div className="section-header">
            <div className="section-icon">
              <Shield size={20} />
            </div>
            <div>
              <h3>Data Management</h3>
              <p className="text-secondary">Export, import, and cache controls</p>
            </div>
          </div>

          <div className="data-actions">
            <button className="btn btn-secondary" onClick={handleExportSettings}>
              <Download size={16} />
              Export Settings
            </button>
            <label className="btn btn-secondary">
              <Upload size={16} />
              Import Settings
              <input
                type="file"
                accept=".json"
                onChange={handleImportSettings}
                style={{ display: 'none' }}
              />
            </label>
            <button className="btn btn-ghost text-danger" onClick={handleClearCache}>
              <Trash2 size={16} />
              Clear Cache
            </button>
          </div>
        </motion.section>

        {/* About */}
        <motion.section className="settings-section card" variants={itemVariants}>
          <div className="section-header">
            <div className="section-icon">
              <Info size={20} />
            </div>
            <div>
              <h3>About AIDB</h3>
              <p className="text-secondary">Version and system information</p>
            </div>
          </div>

          <div className="about-content">
            <div className="about-logo">
              <div className="logo-icon-large">
                <Database size={32} />
              </div>
              <div>
                <h4>AIDB Dashboard</h4>
                <p className="text-muted">AI-Native Database Interface</p>
              </div>
            </div>

            <div className="about-info">
              <div className="info-row">
                <span className="text-secondary">Server Version</span>
                <span className="mono">{health?.version ?? '-'}</span>
              </div>
            </div>
          </div>
        </motion.section>
      </motion.div>

      <style>{`
        .settings {
          display: flex;
          flex-direction: column;
          gap: var(--space-8);
        }

        .settings-header {
          display: flex;
          align-items: flex-start;
          justify-content: space-between;
          gap: var(--space-4);
        }

        .header-content h1 {
          margin-bottom: var(--space-2);
        }

        .btn-success {
          background: var(--accent-success);
          color: var(--bg-void);
          border-color: var(--accent-success);
        }

        .settings-grid {
          display: grid;
          grid-template-columns: repeat(2, 1fr);
          gap: var(--space-6);
        }

        @media (max-width: 1000px) {
          .settings-grid {
            grid-template-columns: 1fr;
          }
        }

        .settings-section {
          display: flex;
          flex-direction: column;
          gap: var(--space-5);
        }

        .section-header {
          display: flex;
          align-items: flex-start;
          gap: var(--space-3);
        }

        .section-icon {
          width: 40px;
          height: 40px;
          background: rgba(240, 180, 41, 0.1);
          border-radius: var(--radius-md);
          display: flex;
          align-items: center;
          justify-content: center;
          color: var(--accent-primary);
          flex-shrink: 0;
        }

        .section-header h3 {
          margin-bottom: var(--space-1);
        }

        .section-header p {
          font-size: 0.875rem;
        }

        .setting-group {
          display: flex;
          flex-direction: column;
          gap: var(--space-2);
        }

        .setting-label {
          font-size: 0.875rem;
          font-weight: 500;
          color: var(--text-secondary);
        }

        .setting-row {
          display: flex;
          align-items: center;
          justify-content: space-between;
        }

        .theme-selector {
          display: flex;
          gap: var(--space-2);
        }

        .theme-option {
          flex: 1;
          display: flex;
          flex-direction: column;
          align-items: center;
          gap: var(--space-2);
          padding: var(--space-4);
          background: var(--bg-deep);
          border: 1px solid var(--border-default);
          border-radius: var(--radius-md);
          color: var(--text-secondary);
          cursor: pointer;
          transition: all var(--transition-fast);
        }

        .theme-option:hover {
          background: var(--bg-elevated);
          color: var(--text-primary);
        }

        .theme-option.active {
          background: rgba(240, 180, 41, 0.1);
          border-color: var(--accent-primary);
          color: var(--accent-primary);
        }

        .theme-option span {
          font-size: 0.75rem;
          font-weight: 500;
        }

        .toggle {
          position: relative;
          width: 48px;
          height: 26px;
          background: var(--bg-deep);
          border: 1px solid var(--border-default);
          border-radius: 13px;
          cursor: pointer;
          transition: all var(--transition-fast);
        }

        .toggle.active {
          background: var(--accent-primary);
          border-color: var(--accent-primary);
        }

        .toggle-thumb {
          position: absolute;
          top: 2px;
          left: 2px;
          width: 20px;
          height: 20px;
          background: var(--text-primary);
          border-radius: 50%;
          transition: transform var(--transition-fast);
        }

        .toggle.active .toggle-thumb {
          transform: translateX(22px);
          background: var(--bg-void);
        }

        .connection-status {
          display: flex;
          align-items: center;
          justify-content: space-between;
          padding: var(--space-3) var(--space-4);
          background: var(--bg-deep);
          border-radius: var(--radius-md);
        }

        .status-indicator {
          display: flex;
          align-items: center;
          gap: var(--space-2);
          font-size: 0.875rem;
          font-weight: 500;
        }

        .status-indicator.success {
          color: var(--accent-success);
        }

        .status-indicator.error {
          color: var(--accent-danger);
        }

        .db-stats {
          display: grid;
          grid-template-columns: repeat(2, 1fr);
          gap: var(--space-3);
        }

        .db-stat {
          padding: var(--space-3);
          background: var(--bg-deep);
          border-radius: var(--radius-sm);
          display: flex;
          flex-direction: column;
          gap: var(--space-1);
        }

        .db-stat-label {
          font-size: 0.75rem;
          color: var(--text-muted);
        }

        .db-stat-value {
          font-size: 1rem;
          font-weight: 600;
          color: var(--text-primary);
        }

        .data-actions {
          display: flex;
          flex-wrap: wrap;
          gap: var(--space-3);
        }

        .data-actions .btn {
          flex: 1;
          min-width: 140px;
        }

        .about-content {
          display: flex;
          flex-direction: column;
          gap: var(--space-5);
        }

        .about-logo {
          display: flex;
          align-items: center;
          gap: var(--space-4);
        }

        .logo-icon-large {
          width: 56px;
          height: 56px;
          background: linear-gradient(135deg, var(--accent-primary) 0%, #d4a012 100%);
          border-radius: var(--radius-lg);
          display: flex;
          align-items: center;
          justify-content: center;
          color: var(--bg-void);
          box-shadow: 0 4px 20px var(--accent-primary-glow);
        }

        .about-logo h4 {
          margin-bottom: var(--space-1);
        }

        .about-info {
          display: flex;
          flex-direction: column;
          gap: var(--space-2);
          padding: var(--space-4);
          background: var(--bg-deep);
          border-radius: var(--radius-md);
        }

        .info-row {
          display: flex;
          justify-content: space-between;
          font-size: 0.875rem;
        }

        select.input {
          appearance: none;
          background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='16' height='16' viewBox='0 0 24 24' fill='none' stroke='%2394a3b8' stroke-width='2' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpolyline points='6 9 12 15 18 9'%3E%3C/polyline%3E%3C/svg%3E");
          background-repeat: no-repeat;
          background-position: right 12px center;
          padding-right: 40px;
          cursor: pointer;
        }

        select.input:disabled {
          opacity: 0.5;
          cursor: not-allowed;
        }
      `}</style>
    </div>
  );
}
