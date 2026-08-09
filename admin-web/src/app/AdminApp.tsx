import {
  Activity,
  BarChart3,
  Boxes,
  Gauge,
  KeyRound,
  LogOut,
  RadioTower,
  Route,
  ScrollText,
} from 'lucide-react'
import { NavLink, Navigate, Route as RouterRoute, Routes } from 'react-router'

import { useSession } from '../features/admin/useSession'
import { DashboardPage } from '../pages/DashboardPage'
import { DeploymentsPage } from '../pages/DeploymentsPage'
import { MetricsPage } from '../pages/MetricsPage'
import { ModelsPage } from '../pages/ModelsPage'
import { ProvidersPage } from '../pages/ProvidersPage'
import { RequestLogsPage } from '../pages/RequestLogsPage'
import { SignInPage } from '../pages/SignInPage'
import { VirtualKeysPage } from '../pages/VirtualKeysPage'

const navItems = [
  { to: '/', label: 'Dashboard', icon: Gauge },
  { to: '/providers', label: 'Providers', icon: RadioTower },
  { to: '/models', label: 'Models', icon: Boxes },
  { to: '/deployments', label: 'Deployments', icon: Route },
  { to: '/virtual-keys', label: 'Virtual Keys', icon: KeyRound },
  { to: '/request-logs', label: 'Request Logs', icon: ScrollText },
  { to: '/metrics', label: 'Metrics', icon: BarChart3 },
]

export function AdminApp() {
  const session = useSession()

  if (session.isChecking) {
    return (
      <main className="boot-screen">
        <Activity aria-hidden="true" size={22} />
        <span>Checking admin session...</span>
      </main>
    )
  }

  if (!session.isActive) {
    return (
      <SignInPage
        error={session.error}
        loading={session.isChecking}
        onSubmit={session.submitToken}
      />
    )
  }

  return (
    <div className="app-shell">
      <aside className="sidebar" aria-label="Admin Console navigation">
        <div className="sidebar-brand">
          <span className="brand-mark">
            <Activity aria-hidden="true" size={18} />
          </span>
          <div>
            <strong>Revue Hub</strong>
            <span>Admin Console</span>
          </div>
        </div>
        <nav className="nav-list">
          {navItems.map((item) => {
            const Icon = item.icon
            return (
              <NavLink
                className={({ isActive }) => (isActive ? 'nav-link active' : 'nav-link')}
                end={item.to === '/'}
                key={item.to}
                to={item.to}
              >
                <Icon aria-hidden="true" size={17} />
                <span>{item.label}</span>
              </NavLink>
            )
          })}
        </nav>
      </aside>
      <div className="workspace">
        <header className="topbar">
          <span className="session-state">Admin session active</span>
          <button className="text-button" onClick={session.endSession} type="button">
            <LogOut aria-hidden="true" size={16} />
            Sign out
          </button>
        </header>
        <main className="content">
          <Routes>
            <RouterRoute
              element={<DashboardPage onUnauthorized={session.expireSession} />}
              path="/"
            />
            <RouterRoute
              element={<ProvidersPage onUnauthorized={session.expireSession} />}
              path="/providers"
            />
            <RouterRoute
              element={<ModelsPage onUnauthorized={session.expireSession} />}
              path="/models"
            />
            <RouterRoute
              element={<DeploymentsPage onUnauthorized={session.expireSession} />}
              path="/deployments"
            />
            <RouterRoute
              element={<VirtualKeysPage onUnauthorized={session.expireSession} />}
              path="/virtual-keys"
            />
            <RouterRoute
              element={<RequestLogsPage onUnauthorized={session.expireSession} />}
              path="/request-logs"
            />
            <RouterRoute
              element={<MetricsPage onUnauthorized={session.expireSession} />}
              path="/metrics"
            />
            <RouterRoute element={<Navigate to="/" replace />} path="*" />
          </Routes>
        </main>
      </div>
    </div>
  )
}
