"use client";

import { ReactNode, useEffect, useState } from "react";

export type Column<T> = {
  key: string;
  label: string;
  render?: (row: T) => ReactNode;
  align?: "start" | "end";
};

/**
 * Table with paging built in (UI spec U-2: long lists must not render every row at
 * once — a finished episode alone has hundreds of job events).
 */
export function DataTable<T>({
  caption,
  columns,
  rows,
  rowKey,
  empty,
  pageSize = 15,
}: {
  caption: string;
  columns: Array<Column<T>>;
  rows: T[];
  rowKey: (row: T, index: number) => string;
  empty: ReactNode;
  pageSize?: number;
}) {
  const [page, setPage] = useState(0);
  const pageCount = Math.max(1, Math.ceil(rows.length / pageSize));

  useEffect(() => {
    if (page > pageCount - 1) setPage(pageCount - 1);
  }, [page, pageCount]);

  if (!rows.length) return <>{empty}</>;

  const start = page * pageSize;
  const visible = rows.slice(start, start + pageSize);

  return (
    <div className="table-wrap">
      <table className="table">
        <caption className="visually-hidden">{caption}</caption>
        <thead>
          <tr>
            {columns.map((column) => (
              <th key={column.key} scope="col" className={column.align === "end" ? "end" : undefined}>
                {column.label}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {visible.map((row, index) => (
            <tr key={rowKey(row, start + index)}>
              {columns.map((column) => (
                <td key={column.key} className={column.align === "end" ? "end" : undefined}>
                  {column.render ? column.render(row) : String((row as Record<string, unknown>)[column.key] ?? "")}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
      {pageCount > 1 ? (
        <div className="table-pager">
          <button className="button" onClick={() => setPage((value) => Math.max(0, value - 1))} disabled={page === 0}>
            Trước
          </button>
          <span>
            {start + 1}–{Math.min(start + pageSize, rows.length)} / {rows.length}
          </span>
          <button
            className="button"
            onClick={() => setPage((value) => Math.min(pageCount - 1, value + 1))}
            disabled={page >= pageCount - 1}
          >
            Sau
          </button>
        </div>
      ) : null}
    </div>
  );
}

/** Percentage bar with the number always printed next to it (UI spec §1.2 "không giấu con số"). */
export function Meter({ value, label }: { value: number; label?: string }) {
  const safe = Math.max(0, Math.min(100, Math.round(value)));
  return (
    <div className="meter">
      <div className="meter-track" role="progressbar" aria-valuenow={safe} aria-valuemin={0} aria-valuemax={100} aria-label={label ?? "Tiến độ"}>
        <div className="meter-fill" style={{ width: `${safe}%` }} />
      </div>
      <span className="meter-value">{safe}%</span>
    </div>
  );
}

export function KeyValue({ items }: { items: Array<{ label: string; value: ReactNode }> }) {
  return (
    <dl className="kv">
      {items.map((item) => (
        <div key={item.label}>
          <dt>{item.label}</dt>
          <dd>{item.value === "" || item.value === null || item.value === undefined ? "chưa có" : item.value}</dd>
        </div>
      ))}
    </dl>
  );
}
