import type { ReactNode } from 'react'

export interface Column<T> {
  key: string
  header: string
  render: (row: T) => ReactNode
}

interface ResourceTableProps<T> {
  columns: Column<T>[]
  emptyLabel: string
  getRowKey: (row: T, index: number) => string
  rows: T[]
}

export function ResourceTable<T>({
  columns,
  emptyLabel,
  getRowKey,
  rows,
}: ResourceTableProps<T>) {
  if (rows.length === 0) {
    return <p className="empty-state">{emptyLabel}</p>
  }

  return (
    <div className="table-scroll">
      <table className="data-table">
        <thead>
          <tr>
            {columns.map((column) => (
              <th key={column.key}>{column.header}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((row, index) => (
            <tr key={getRowKey(row, index)}>
              {columns.map((column) => (
                <td key={column.key}>{column.render(row)}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}
