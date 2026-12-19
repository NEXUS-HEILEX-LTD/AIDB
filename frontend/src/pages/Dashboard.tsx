import { useQuery } from '@tanstack/react-query';
import { motion } from 'framer-motion';
import {
  Database,
  Activity,
  Clock,
  Zap,
  Server,
  HardDrive,
  ArrowUpRight,
  RefreshCw,
} from 'lucide-react';
import { api } from '../api/client';
import { ErrorBanner } from '../components/ErrorBanner';
import { useRefreshInterval } from '../lib/settings';

function formatUptime(seconds: number): string {
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  const mins = Math.floor((seconds % 3600) / 60);
  const secs = Math.floor(seconds % 60);

  if (days > 0) return `${days}d ${hours}h ${mins}m`;
  if (hours > 0) return `${hours}h ${mins}m ${secs}s`;
  if (mins > 0) return `${mins}m ${secs}s`;
  return `${secs}s`;
}

function formatNumber(num: number): string {
  if (num >= 1000000) return `${(num / 1000000).toFixed(1)}M`;
  if (num >= 1000) return `${(num / 1000).toFixed(1)}K`;
  return num.toString();
}

const containerVariants = {
  hidden: { opacity: 0 },
  visible: {
    opacity: 1,
    transition: {
      staggerChildren: 0.1,
    },
  },
};

const itemVariants = {
  hidden: { opacity: 0, y: 20 },
  visible: { opacity: 1, y: 0 },
};

export function Dashboard() {
  const refetchInterval = useRefreshInterval();
  const { data: metrics, isLoading, refetch, error: metricsError } = useQuery({
    queryKey: ['metrics'],
    queryFn: () => api.getMetrics(),
    refetchInterval,
  });

  const { data: health } = useQuery({
    queryKey: ['health'],
    queryFn: () => api.getHealth(),
    refetchInterval,
  });

  // Storage and WAL status come from the server's readiness check
  const { data: ready, error: readyError } = useQuery({
    queryKey: ['ready'],
    queryFn: () => api.getReady(),
    refetchInterval,
  });
  const storageOk = ready?.storage === 'ok';
  const walOk = ready?.wal === 'ok';
  const walLabel = !ready
    ? 'Unknown'
    : walOk
      ? 'Writable'
      : ready.wal === 'disabled'
        ? 'Disabled'
        : 'Unavailable';

  const stats = [
    {
      label: 'Memory Objects',
      value: formatNumber(metrics?.memory_objects || 0),
      icon: Database,
      color: 'var(--accent-primary)',
      bgColor: 'rgba(240, 180, 41, 0.1)',
    },
    {
      label: 'Total Queries',
      value: formatNumber(metrics?.queries_total || 0),
      icon: Zap,
      color: 'var(--accent-secondary)',
      bgColor: 'rgba(34, 211, 238, 0.1)',
    },
    {
      label: 'HTTP Requests',
      value: formatNumber(metrics?.requests_total || 0),
      icon: Activity,
      color: 'var(--accent-success)',
      bgColor: 'rgba(52, 211, 153, 0.1)',
    },
    {
      label: 'Uptime',
      value: formatUptime(metrics?.uptime_seconds || 0),
      icon: Clock,
      color: 'var(--accent-warning)',
      bgColor: 'rgba(251, 191, 36, 0.1)',
    },
  ];

  return (
    <div className="dashboard">
      {/* Header */}
      <motion.div
        className="dashboard-header"
        initial={{ opacity: 0, y: -20 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.5 }}
      >
        <div className="header-content">
          <h1>Dashboard</h1>
          <p className="text-secondary">
            Monitor your AI-native database in real-time
          </p>
        </div>
        <button
          className="btn btn-secondary"
          onClick={() => refetch()}
          disabled={isLoading}
        >
          <RefreshCw size={16} className={isLoading ? 'spinning' : ''} />
          Refresh
        </button>
      </motion.div>

      {/* Stats Grid */}
      <motion.div
        className="stats-grid"
        variants={containerVariants}
        initial="hidden"
        animate="visible"
      >
        {stats.map((stat) => (
          <motion.div
            key={stat.label}
            className="stat-card card"
            variants={itemVariants}
            whileHover={{ scale: 1.02, y: -4 }}
            transition={{ duration: 0.2 }}
          >
            <div className="stat-header">
              <div
                className="stat-icon"
                style={{ background: stat.bgColor, color: stat.color }}
              >
                <stat.icon size={20} />
              </div>
              <span className="stat-label">{stat.label}</span>
            </div>
            <div className="stat-value" style={{ color: stat.color }}>
              {isLoading ? (
                <div className="skeleton" style={{ width: '80px', height: '36px' }} />
              ) : (
                stat.value
              )}
            </div>
          </motion.div>
        ))}
      </motion.div>

      {/* System Status */}
      <motion.div
        className="status-section"
        initial={{ opacity: 0, y: 20 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ delay: 0.4 }}
      >
        <div className="section-header">
          <h3>System Status</h3>
        </div>

        <ErrorBanner error={readyError ?? metricsError} />

        <div className="status-grid">
          <div className="status-item card">
            <div className="status-item-header">
              <Server size={18} />
              <span>API Server</span>
            </div>
            <div className="status-item-content">
              <div className={`status-dot ${health?.status === 'healthy' ? 'status-dot-success' : 'status-dot-danger'}`} />
              <span className={health?.status === 'healthy' ? 'text-success' : 'text-danger'}>
                {health?.status === 'healthy' ? 'Operational' : 'Offline'}
              </span>
            </div>
            <div className="status-version mono">v{health?.version || '0.1.0'}</div>
          </div>

          <div className="status-item card">
            <div className="status-item-header">
              <HardDrive size={18} />
              <span>Storage Engine</span>
            </div>
            <div className="status-item-content">
              <div className={`status-dot ${storageOk ? 'status-dot-success' : 'status-dot-danger'}`} />
              <span className={storageOk ? 'text-success' : 'text-danger'} title={ready?.storage}>
                {!ready ? 'Unknown' : storageOk ? 'Ready' : 'Unavailable'}
              </span>
            </div>
            <div className="status-version mono">RocksDB</div>
          </div>

          <div className="status-item card">
            <div className="status-item-header">
              <Database size={18} />
              <span>Write-Ahead Log</span>
            </div>
            <div className="status-item-content">
              <div className={`status-dot ${walOk ? 'status-dot-success' : 'status-dot-danger'}`} />
              <span className={walOk ? 'text-success' : 'text-danger'} title={ready?.wal}>
                {walLabel}
              </span>
            </div>
            <div className="status-version mono">
              {ready?.wal_sequence != null ? `seq ${ready.wal_sequence}` : 'WAL'}
            </div>
          </div>
        </div>
      </motion.div>

      {/* Quick Actions */}
      <motion.div
        className="actions-section"
        initial={{ opacity: 0, y: 20 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ delay: 0.5 }}
      >
        <div className="section-header">
          <h3>Quick Actions</h3>
        </div>

        <div className="actions-grid">
          <a href="/query" className="action-card card card-glow">
            <div className="action-content">
              <Zap size={24} className="text-accent" />
              <div>
                <h4>Execute Query</h4>
                <p className="text-secondary">Run MemQL queries against your data</p>
              </div>
            </div>
            <ArrowUpRight size={20} className="text-muted" />
          </a>

          <a href="/memories" className="action-card card card-glow">
            <div className="action-content">
              <Database size={24} className="text-cyan" />
              <div>
                <h4>Browse Memories</h4>
                <p className="text-secondary">View and manage stored memories</p>
              </div>
            </div>
            <ArrowUpRight size={20} className="text-muted" />
          </a>
        </div>
      </motion.div>

      <style>{`
        .dashboard {
          display: flex;
          flex-direction: column;
          gap: var(--space-8);
        }

        .dashboard-header {
          display: flex;
          align-items: flex-start;
          justify-content: space-between;
          gap: var(--space-4);
        }

        .header-content h1 {
          margin-bottom: var(--space-2);
        }

        .spinning {
          animation: spin 1s linear infinite;
        }

        @keyframes spin {
          from { transform: rotate(0deg); }
          to { transform: rotate(360deg); }
        }

        .stats-grid {
          display: grid;
          grid-template-columns: repeat(4, 1fr);
          gap: var(--space-6);
        }

        @media (max-width: 1200px) {
          .stats-grid {
            grid-template-columns: repeat(2, 1fr);
          }
        }

        .stat-card {
          position: relative;
          overflow: hidden;
        }

        .stat-card::before {
          content: '';
          position: absolute;
          top: 0;
          left: 0;
          right: 0;
          height: 2px;
          background: linear-gradient(90deg, var(--accent-primary), transparent);
          opacity: 0;
          transition: opacity var(--transition-base);
        }

        .stat-card:hover::before {
          opacity: 1;
        }

        .stat-header {
          display: flex;
          align-items: center;
          gap: var(--space-3);
          margin-bottom: var(--space-4);
        }

        .stat-icon {
          width: 40px;
          height: 40px;
          border-radius: var(--radius-md);
          display: flex;
          align-items: center;
          justify-content: center;
        }

        .stat-label {
          font-size: 0.875rem;
          color: var(--text-secondary);
          font-weight: 500;
        }

        .stat-value {
          font-family: var(--font-mono);
          font-size: 2rem;
          font-weight: 700;
          letter-spacing: -0.02em;
        }

        .section-header {
          margin-bottom: var(--space-4);
        }

        .section-header h3 {
          color: var(--text-primary);
          font-weight: 600;
        }

        @media (max-width: 768px) {
          .section-header h3 {
            font-size: 1.125rem;
          }
        }

        .status-grid {
          display: grid;
          grid-template-columns: repeat(3, 1fr);
          gap: var(--space-4);
        }

        @media (max-width: 900px) {
          .status-grid {
            grid-template-columns: 1fr;
          }
        }

        .status-item {
          display: flex;
          flex-direction: column;
          gap: var(--space-3);
        }

        .status-item-header {
          display: flex;
          align-items: center;
          gap: var(--space-2);
          color: var(--text-secondary);
          font-weight: 500;
        }

        .status-item-content {
          display: flex;
          align-items: center;
          gap: var(--space-2);
          font-weight: 500;
        }

        .status-version {
          font-size: 0.75rem;
          color: var(--text-muted);
        }

        .actions-grid {
          display: grid;
          grid-template-columns: repeat(2, 1fr);
          gap: var(--space-4);
        }

        @media (max-width: 768px) {
          .actions-grid {
            grid-template-columns: 1fr;
          }
        }

        .action-card {
          display: flex;
          align-items: center;
          justify-content: space-between;
          text-decoration: none;
          cursor: pointer;
        }

        .action-card:hover {
          transform: translateY(-2px);
        }

        .action-content {
          display: flex;
          align-items: center;
          gap: var(--space-4);
        }

        .action-content h4 {
          color: var(--text-primary);
          margin-bottom: var(--space-1);
          font-weight: 600;
        }

        .action-content p {
          font-size: 0.875rem;
          color: var(--text-secondary);
        }

        @media (max-width: 768px) {
          .action-content h4 {
            font-size: 1rem;
          }

          .action-content p {
            font-size: 0.8125rem;
            color: var(--text-muted);
          }
        }
      `}</style>
    </div>
  );
}
