import React, { useEffect, useState, useCallback } from 'react';
import { BarChart3 } from 'lucide-react';
import { AreaChart, Area, XAxis, YAxis, Tooltip, ResponsiveContainer, LineChart, Line, BarChart, Bar, Cell } from 'recharts';
import api from '../api/client';
import { useUIStore } from '../store';
import { EmptyState, ErrorState, StatCard } from './ui';

export const RANGES = [['1h', 'Last hour'], ['6h', '6 hours'], ['24h', '24 hours'], ['7d', '7 days'], ['30d', '30 days'], ['90d', '90 days']];

const fmtTs = (ts, range) => {
  const d = new Date(ts);
  return ['7d', '30d', '90d'].includes(range) ? d.toLocaleDateString([], { month: 'short', day: 'numeric' }) : d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
};

// Persisted query history. scope="admin": global request totals + per-tenant drill-down.
// scope="tenant": the signed-in customer's own tenant only (the API enforces this).
export default function AnalyticsHistory({ scope }) {
  const theme = useUIStore((s) => s.theme);
  const [range, setRange] = useState('24h');
  const [tenant, setTenant] = useState('');
  const [zone, setZone] = useState('');
  const [interval, setIntervalChoice] = useState('auto');
  const [tenants, setTenants] = useState([]);
  const [state, setState] = useState({ phase: 'loading' });

  useEffect(() => {
    const t = localStorage.getItem('token'); if (t) api.setToken(t);
    if (scope === 'admin') api.get('/api/v1/tenants').then((r) => setTenants(r.data || [])).catch(() => {});
  }, [scope]);

  const load = useCallback(async () => {
    try {
      const params = { range };
      if (tenant) params.tenant_id = tenant;
      if (zone) params.zone = zone;
      if (interval !== 'auto') params.interval = interval;
      const [tn, gl] = await Promise.all([
        api.get('/api/v1/analytics/tenant', { params }),
        scope === 'admin' ? api.get('/api/v1/analytics/global', { params: { range, ...(interval !== 'auto' ? { interval } : {}) } }) : Promise.resolve(null),
      ]);
      setState({ phase: 'ok', tn: tn.data, gl: gl?.data });
    } catch (e) {
      setState({ phase: 'error', message: e.response?.data?.error || e.message });
    }
  }, [range, tenant, zone, interval, scope]);

  useEffect(() => { setState((s) => (s.phase === 'ok' ? s : { phase: 'loading' })); load(); const id = setInterval(load, 60000); return () => clearInterval(id); }, [load]);

  const grid = theme === 'dark' ? '#2a2a2a' : '#e5e5e5';
  const tick = theme === 'dark' ? '#a3a3a3' : '#737373';
  const chartInk = theme === 'dark' ? '#fafafa' : '#0a0a0a';
  const tipItem = { color: chartInk };
  const tip = { background: theme === 'dark' ? '#171717' : '#ffffff', border: `1px solid ${grid}`, borderRadius: 12, fontSize: 12, color: chartInk };
  const tn = state.tn; const gl = state.gl;
  const rows = (tn?.series || []).map((p) => ({ t: fmtTs(p.ts, range), queries: p.queries, failed: p.failed }));
  const globalRows = (gl?.series || []).map((p) => ({ t: fmtTs(p.ts, range), requests: p.requests }));
  const usage = (tn?.usage || []).map((p) => ({ t: fmtTs(p.ts, range), zones: p.zones, records: p.records }));
  const hasZoneData = (tn?.zones || []).length > 0;
  const bd = tn?.breakdown || {};
  const qtypes = bd.qtypes || [];
  const countries = bd.countries || [];
  const maxCountry = Math.max(1, ...countries.map((c) => c.queries));
  const palette = theme === 'dark'
    ? ['#fafafa', '#d4d4d4', '#a3a3a3', '#737373', '#525252', '#404040', '#e5e5e5', '#8a8a8a']
    : ['#0a0a0a', '#404040', '#737373', '#a3a3a3', '#d4d4d4', '#171717', '#8a8a8a', '#525252'];

  return (
    <section aria-label="Query history" data-testid="analytics-history" className="space-y-6">
      <div className="card p-4 flex flex-wrap items-end gap-3">
        <div>
          <label className="block text-xs text-muted mb-1" htmlFor="an-range">Time range</label>
          <select id="an-range" className="select" value={range} onChange={(e) => setRange(e.target.value)}>
            {RANGES.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
          </select>
        </div>
        {scope === 'admin' && (
          <div>
            <label className="block text-xs text-muted mb-1" htmlFor="an-tenant">Tenant</label>
            <select id="an-tenant" className="select" value={tenant} onChange={(e) => { setTenant(e.target.value); setZone(''); }}>
              <option value="">All tenants</option>
              {tenants.map((t) => <option key={t.id} value={t.id}>{t.name}</option>)}
            </select>
          </div>
        )}
        <div>
          <label className="block text-xs text-muted mb-1" htmlFor="an-interval">Interval</label>
          <select id="an-interval" className="select" value={interval} onChange={(e) => setIntervalChoice(e.target.value)}>
            {[['auto', 'Automatic'], ['1m', '1 minute'], ['5m', '5 minutes'], ['15m', '15 minutes'], ['1h', '1 hour'], ['6h', '6 hours'], ['1d', '1 day']].map(([v, l]) => <option key={v} value={v}>{l}</option>)}
          </select>
        </div>
        <div>
          <label className="block text-xs text-muted mb-1" htmlFor="an-zone">Zone</label>
          <select id="an-zone" className="select" value={zone} onChange={(e) => setZone(e.target.value)}>
            <option value="">All zones</option>
            {(tn?.zones || []).map((z) => <option key={z.domain} value={z.domain}>{z.domain}</option>)}
          </select>
        </div>
        <p className="text-xs text-muted ml-auto">History is kept for {tn?.retention_days ?? '…'} days.</p>
      </div>

      {state.phase === 'error' && <ErrorState title="Could not load analytics" description={state.message} onRetry={load} />}
      {state.phase === 'loading' && <div className="card p-5"><div className="skeleton h-40 w-full" /></div>}

      {state.phase === 'ok' && (
        <>
          <div className="grid sm:grid-cols-3 gap-4">
            <StatCard icon={BarChart3} label={scope === 'admin' && !tenant ? 'Queries to zones' : 'Queries'} value={Number(tn.total_queries).toLocaleString()} hint={`in the selected range`} />
            {scope === 'admin' && <StatCard label="All requests (incl. unknown names)" value={Number(gl?.total || 0).toLocaleString()} hint="global DNS server counter" />}
            <StatCard label="Failed answers" value={Number((tn.series || []).reduce((a, p) => a + p.failed, 0)).toLocaleString()} hint="SERVFAIL, REFUSED, …" />
          </div>

          <div className="card">
            <div className="px-5 py-4 border-b border-line"><h2 className="panel-title">Queries over time</h2></div>
            <div className="p-5 h-64" data-testid="queries-chart">
              {rows.length === 0 ? (
                <EmptyState icon={BarChart3} title="No per-zone query data in this range"
                  description={scope === 'admin'
                    ? 'Per-zone attribution needs the DNS server to run with DNS_ZONE_QUERY_METRICS=true and DNS_METRICS_URL set on the control API. Nothing is estimated.'
                    : 'No queries for your zones have been recorded yet in this range.'} />
              ) : (
                <ResponsiveContainer width="100%" height="100%">
                  <AreaChart data={rows} margin={{ left: 0, right: 8 }}>
                    <XAxis dataKey="t" tick={{ fill: tick, fontSize: 11 }} stroke={grid} minTickGap={24} />
                    <YAxis tick={{ fill: tick, fontSize: 11 }} stroke={grid} width={44} />
                    <Tooltip itemStyle={tipItem} contentStyle={tip} />
                    <Area type="monotone" dataKey="queries" stroke={chartInk} strokeWidth={2} fill={chartInk} fillOpacity={0.06} />
                    <Area type="monotone" dataKey="failed" stroke={theme === 'dark' ? '#737373' : '#a3a3a3'} strokeWidth={1.5} fill="none" />
                  </AreaChart>
                </ResponsiveContainer>
              )}
            </div>
            {rows.length > 0 && <details className="px-5 pb-5 text-sm">
              <summary className="cursor-pointer text-ink">View query history as a table</summary>
              <div className="overflow-x-auto mt-3"><table className="table"><caption>Queries and failed answers over time</caption><thead><tr><th scope="col">Time</th><th scope="col">Queries</th><th scope="col">Failed</th></tr></thead>
                <tbody>{rows.map((point, index) => <tr key={index}><th scope="row">{point.t}</th><td>{point.queries}</td><td>{point.failed}</td></tr>)}</tbody></table></div>
            </details>}
          </div>

          {scope === 'admin' && !tenant && globalRows.length > 0 && (
            <div className="card">
              <div className="px-5 py-4 border-b border-line"><h2 className="panel-title">All requests (global counter)</h2></div>
              <div className="p-5 h-52"><ResponsiveContainer width="100%" height="100%"><LineChart data={globalRows}>
                <XAxis dataKey="t" tick={{ fill: tick, fontSize: 11 }} stroke={grid} minTickGap={32} /><YAxis tick={{ fill: tick, fontSize: 11 }} stroke={grid} width={48} /><Tooltip contentStyle={tip} itemStyle={tipItem} />
                <Line type="monotone" dataKey="requests" stroke={chartInk} strokeWidth={2} dot={false} /></LineChart></ResponsiveContainer></div>
              <details className="px-5 pb-5 text-sm"><summary className="cursor-pointer text-ink">View global request history as a table</summary>
                <div className="overflow-x-auto mt-3"><table className="table"><caption>All DNS requests over time</caption><thead><tr><th scope="col">Time</th><th scope="col">Requests</th></tr></thead>
                  <tbody>{globalRows.map((point, index) => <tr key={index}><th scope="row">{point.t}</th><td>{point.requests}</td></tr>)}</tbody></table></div>
              </details>
            </div>
          )}

          <div className="grid lg:grid-cols-2 gap-6" data-testid="breakdowns">
            <div className="card">
              <div className="px-5 py-4 border-b border-line"><h2 className="panel-title">Queries by record type</h2></div>
              <div className="p-5" data-testid="qtype-chart">
                {qtypes.length === 0 ? (
                  <EmptyState title="No record-type data in this range" description={scope === 'admin' ? 'Needs DNS_ZONE_QUERY_METRICS=true and DNS_ZONE_BREAKDOWN=true on the DNS server.' : 'No queries recorded yet.'} />
                ) : (
                  <div style={{ height: Math.max(160, qtypes.length * 30 + 20) }}>
                    <ResponsiveContainer width="100%" height="100%">
                      <BarChart data={qtypes} layout="vertical" margin={{ left: 8, right: 16 }}>
                        <XAxis type="number" tick={{ fill: tick, fontSize: 11 }} stroke={grid} />
                        <YAxis type="category" dataKey="qtype" width={64} tick={{ fill: tick, fontSize: 11 }} stroke={grid} />
                        <Tooltip contentStyle={tip} itemStyle={tipItem} cursor={{ fill: 'transparent' }} />
                        <Bar dataKey="queries" radius={[0, 4, 4, 0]}>{qtypes.map((_, i) => <Cell key={i} fill={palette[i % palette.length]} />)}</Bar>
                      </BarChart>
                    </ResponsiveContainer>
                  </div>
                )}
                {qtypes.length > 0 && <table className="sr-only"><caption>Queries by record type</caption><tbody>{qtypes.map((x) => <tr key={x.qtype}><th scope="row">{x.qtype}</th><td>{x.queries}</td></tr>)}</tbody></table>}
              </div>
            </div>
            <div className="card">
              <div className="px-5 py-4 border-b border-line flex items-center justify-between"><h2 className="panel-title">Queries by country</h2>
                {bd.geoip?.available && <span className={bd.geoip.stale ? 'badge-warning' : 'badge-default'} title="Age of the GeoIP database used by the DNS server">GeoIP database {bd.geoip.age_days} days old{bd.geoip.stale ? ' — stale' : ''}</span>}
              </div>
              <div className="p-5" data-testid="country-chart">
                {bd.country_status === 'geoip_unavailable' && <p role="status" className="text-sm text-warning-700 dark:text-warning-400 mb-3">The DNS server has no GeoIP database loaded, so countries cannot be determined. These queries are shown as &quot;GeoIP database unavailable&quot;, not as an unknown country.</p>}
                {countries.length === 0 ? (
                  <EmptyState title="No country data in this range" description={scope === 'admin' ? 'Needs DNS_ZONE_BREAKDOWN=true on the DNS server. Country is derived from the resolver address (or ECS subnet); the address itself is never stored.' : 'No queries recorded yet.'} />
                ) : (
                  <ul className="space-y-2">
                    {countries.map((c, i) => (
                      <li key={(c.code || c.kind) + i} className="text-sm">
                        <div className="flex justify-between"><span className="text-ink">{c.code ? <><span className="font-mono">{c.code}</span></> : c.label}</span><span className="tabular-nums text-muted">{c.queries.toLocaleString()}</span></div>
                        <div className="h-1.5 rounded-full bg-ink/10 overflow-hidden mt-1" aria-hidden="true"><div className={`h-full ${c.code ? 'bg-accent' : 'bg-muted'}`} style={{ width: `${Math.max(2, (c.queries / maxCountry) * 100)}%` }} /></div>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </div>
          </div>

          <div className="grid lg:grid-cols-2 gap-6">
            <div className="card overflow-hidden">
              <div className="px-5 py-4 border-b border-line"><h2 className="panel-title">Top zones</h2></div>
              <div className="overflow-x-auto" tabIndex={0} role="region" aria-label="Scrollable table"><table className="table" data-testid="top-zones"><thead><tr><th>Zone</th><th className="text-right">Queries</th><th className="text-right">Failed</th></tr></thead>
                <tbody>{(tn.zones || []).map((z) => <tr key={z.domain}><td className="font-mono text-xs">{z.domain}</td><td className="text-right tabular-nums">{z.queries.toLocaleString()}</td><td className="text-right tabular-nums">{z.failed.toLocaleString()}</td></tr>)}
                  {!hasZoneData && <tr><td colSpan="3"><EmptyState title="No data" /></td></tr>}</tbody></table></div>
            </div>
            <div className="card">
              <div className="px-5 py-4 border-b border-line"><h2 className="panel-title">Zones & records over time</h2></div>
              <div className="p-5 h-56">
                {usage.length < 2 ? <EmptyState title="Collecting usage snapshots…" description="One snapshot is stored per hour." /> : (
                  <ResponsiveContainer width="100%" height="100%"><LineChart data={usage}>
                    <XAxis dataKey="t" tick={{ fill: tick, fontSize: 11 }} stroke={grid} minTickGap={32} /><YAxis tick={{ fill: tick, fontSize: 11 }} stroke={grid} width={40} /><Tooltip contentStyle={tip} itemStyle={tipItem} />
                    <Line type="monotone" dataKey="zones" stroke={chartInk} strokeWidth={2} dot={false} /><Line type="monotone" dataKey="records" stroke={theme === 'dark' ? '#737373' : '#a3a3a3'} strokeWidth={2} dot={false} /></LineChart></ResponsiveContainer>
                )}
              </div>
              {usage.length > 0 && <details className="px-5 pb-5 text-sm"><summary className="cursor-pointer text-ink">View zone and record usage as a table</summary>
                <div className="overflow-x-auto mt-3"><table className="table"><caption>Zone and record counts over time</caption><thead><tr><th scope="col">Time</th><th scope="col">Zones</th><th scope="col">Records</th></tr></thead>
                  <tbody>{usage.map((point, index) => <tr key={index}><th scope="row">{point.t}</th><td>{point.zones}</td><td>{point.records}</td></tr>)}</tbody></table></div>
              </details>}
            </div>
          </div>
        </>
      )}
    </section>
  );
}
