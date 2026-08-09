interface StatusBadgeProps {
  tone?: 'good' | 'neutral' | 'warn'
  children: string
}

export function StatusBadge({ children, tone = 'neutral' }: StatusBadgeProps) {
  return <span className={`status-badge status-badge--${tone}`}>{children}</span>
}
