import { NavLink, Outlet, useLocation } from 'react-router-dom';
import { motion, AnimatePresence } from 'framer-motion';
import {
  LayoutDashboard,
  Database,
  Terminal,
  Settings,
  Activity,
  Zap,
  Shield,
} from 'lucide-react';
import { useEffect } from 'react';
import { useQuery } from '@tanstack/react-query';
import { api } from '../api/client';
import { useRefreshInterval, useSettings } from '../lib/settings';
import { ParticleField } from './ParticleField';

const navItems = [
  { path: '/', icon: LayoutDashboard, label: 'Dashboard' },
  { path: '/memories', icon: Database, label: 'Memories' },
  { path: '/query', icon: Terminal, label: 'Query' },
  { path: '/access-control', icon: Shield, label: 'Access Control' },
  { path: '/settings', icon: Settings, label: 'Settings' },
];

export function Layout() {
  const location = useLocation();
  const { theme } = useSettings();
  const refetchInterval = useRefreshInterval();

  // Apply the saved theme on every page, not only once Settings is opened
  useEffect(() => {
    document.documentElement.setAttribute('data-theme', theme);
  }, [theme]);

  const { data: health } = useQuery({
    queryKey: ['health'],
    queryFn: () => api.getHealth(),
    refetchInterval,
  });

  const isHealthy = health?.status === 'healthy';

  return (
    <div className="app-layout">
      {/* Animated background */}
      <ParticleField />

      {/* Noise texture overlay */}
      <div className="noise-overlay" />

      {/* Sidebar */}
      <aside className="sidebar">
        {/* Logo */}
        <div className="sidebar-header">
          <motion.div
            className="logo"
            initial={{ opacity: 0, x: -20 }}
            animate={{ opacity: 1, x: 0 }}
            transition={{ duration: 0.5 }}
          >
            <div className="logo-icon">
              <Zap size={24} />
            </div>
            <div className="logo-text">
              <span className="logo-name">AIDB</span>
              <span className="logo-version">v{health?.version || '0.1.0'}</span>
            </div>
          </motion.div>
        </div>

        {/* Navigation */}
        <nav className="sidebar-nav">
          {navItems.map((item, index) => (
            <motion.div
              key={item.path}
              initial={{ opacity: 0, x: -20 }}
              animate={{ opacity: 1, x: 0 }}
              transition={{ duration: 0.3, delay: index * 0.1 }}
            >
              <NavLink
                to={item.path}
                className={({ isActive }) =>
                  `nav-item ${isActive ? 'nav-item-active' : ''}`
                }
              >
                <item.icon size={20} />
                <span>{item.label}</span>
                {location.pathname === item.path && (
                  <motion.div
                    className="nav-indicator"
                    layoutId="nav-indicator"
                    transition={{ type: 'spring', stiffness: 500, damping: 30 }}
                  />
                )}
              </NavLink>
            </motion.div>
          ))}
        </nav>

        {/* Status footer */}
        <div className="sidebar-footer">
          <div className="status-card">
            <div className="status-header">
              <Activity size={16} />
              <span>System Status</span>
            </div>
            <div className="status-indicator">
              <div className={`status-dot ${isHealthy ? 'status-dot-success' : 'status-dot-danger'}`} />
              <span className={isHealthy ? 'text-success' : 'text-danger'}>
                {isHealthy ? 'Operational' : 'Offline'}
              </span>
            </div>
          </div>
        </div>
      </aside>

      {/* Main content */}
      <main className="main-content">
        <AnimatePresence mode="wait">
          <motion.div
            key={location.pathname}
            initial={{ opacity: 0, y: 20 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: -20 }}
            transition={{ duration: 0.3 }}
            className="page-container"
          >
            <Outlet />
          </motion.div>
        </AnimatePresence>
      </main>

      <style>{`
        .app-layout {
          display: flex;
          min-height: 100vh;
          position: relative;
        }

        .sidebar {
          width: 260px;
          background: linear-gradient(180deg, var(--bg-surface) 0%, var(--bg-deep) 100%);
          border-right: 1px solid var(--border-subtle);
          display: flex;
          flex-direction: column;
          position: fixed;
          top: 0;
          left: 0;
          height: 100vh;
          z-index: 100;
        }

        .sidebar-header {
          padding: var(--space-6);
          border-bottom: 1px solid var(--border-subtle);
        }

        .logo {
          display: flex;
          align-items: center;
          gap: var(--space-3);
        }

        .logo-icon {
          width: 44px;
          height: 44px;
          background: linear-gradient(135deg, var(--accent-primary) 0%, #d4a012 100%);
          border-radius: var(--radius-md);
          display: flex;
          align-items: center;
          justify-content: center;
          color: var(--bg-void);
          box-shadow: 0 4px 20px var(--accent-primary-glow);
        }

        .logo-text {
          display: flex;
          flex-direction: column;
        }

        .logo-name {
          font-family: var(--font-mono);
          font-size: 1.25rem;
          font-weight: 700;
          letter-spacing: 0.1em;
          color: var(--text-primary);
        }

        .logo-version {
          font-family: var(--font-mono);
          font-size: 0.7rem;
          color: var(--text-muted);
        }

        .sidebar-nav {
          flex: 1;
          padding: var(--space-4);
          display: flex;
          flex-direction: column;
          gap: var(--space-2);
        }

        .nav-item {
          position: relative;
          display: flex;
          align-items: center;
          gap: var(--space-3);
          padding: var(--space-3) var(--space-4);
          border-radius: var(--radius-md);
          color: var(--text-secondary);
          text-decoration: none;
          font-weight: 500;
          transition: all var(--transition-fast);
        }

        .nav-item:hover {
          color: var(--text-primary);
          background: var(--bg-elevated);
        }

        .nav-item-active {
          color: var(--accent-primary);
          background: rgba(240, 180, 41, 0.1);
        }

        .nav-indicator {
          position: absolute;
          left: 0;
          top: 50%;
          transform: translateY(-50%);
          width: 3px;
          height: 24px;
          background: var(--accent-primary);
          border-radius: 0 2px 2px 0;
        }

        .sidebar-footer {
          padding: var(--space-4);
          border-top: 1px solid var(--border-subtle);
        }

        .status-card {
          background: var(--bg-deep);
          border: 1px solid var(--border-subtle);
          border-radius: var(--radius-md);
          padding: var(--space-4);
        }

        .status-header {
          display: flex;
          align-items: center;
          gap: var(--space-2);
          font-size: 0.75rem;
          font-weight: 600;
          text-transform: uppercase;
          letter-spacing: 0.05em;
          color: var(--text-muted);
          margin-bottom: var(--space-3);
        }

        .status-indicator {
          display: flex;
          align-items: center;
          gap: var(--space-2);
          font-size: 0.875rem;
          font-weight: 500;
        }

        .main-content {
          flex: 1;
          margin-left: 260px;
          min-height: 100vh;
          position: relative;
          z-index: 1;
        }

        .page-container {
          padding: var(--space-8);
          max-width: 1400px;
        }
      `}</style>
    </div>
  );
}
