import React from 'react'
import api from '../api/client'
import { useConfirm } from './ui'

// DNSSEC management for one zone: enable (key generation), the DS record to publish at the
// registrar, key rollover and a guarded disable.
export default function DnssecTab({ zone, canManage, onChanged }) {
  const askConfirm = useConfirm()
  const [info, setInfo] = React.useState(null)
  const [algorithm, setAlgorithm] = React.useState('ECDSAP256SHA256')
  const [msg, setMsg] = React.useState(null)
  const [busy, setBusy] = React.useState(false)
  const [confirmDs, setConfirmDs] = React.useState(false)
  const [incident, setIncident] = React.useState('')
  const [confirmRetireDs, setConfirmRetireDs] = React.useState(false)
  const [proofType, setProofType] = React.useState('nsec')
  const [nsec3Salt, setNsec3Salt] = React.useState('')
  const [nsec3Iterations, setNsec3Iterations] = React.useState(0)
  const [nsec3OptOut, setNsec3OptOut] = React.useState(false)
  const err = (e) => setMsg({ bad: true, text: e.response?.data?.details || e.response?.data?.error || e.message })

  const load = React.useCallback(async () => {
    try {
      const next = (await api.get(`/api/v1/zones/${zone.id}/dnssec`)).data
      setInfo(next)
      setProofType(next.proof?.type || 'nsec')
      setNsec3Salt(next.proof?.nsec3_salt || '')
      setNsec3Iterations(next.proof?.nsec3_iterations || 0)
      setNsec3OptOut(!!next.proof?.nsec3_opt_out)
    } catch (e) { err(e) }
  }, [zone.id])
  React.useEffect(() => { load() }, [load])

  const act = async (path, body, ok) => {
    setBusy(true); setMsg(null)
    try {
      const r = await api.post(`/api/v1/zones/${zone.id}/dnssec/${path}`, body)
      setInfo(r.data)
      setMsg({ text: r.data?.publish_warning ? `${ok} (warning: ${r.data.publish_warning})` : ok, bad: !!r.data?.publish_warning })
      onChanged && onChanged()
    } catch (e) { err(e) }
    setBusy(false)
  }

  const saveProof = async () => {
    setBusy(true); setMsg(null)
    try {
      const r = await api.put(`/api/v1/zones/${zone.id}/dnssec/proof`, {
        proof_type: proofType,
        nsec3_salt: proofType === 'nsec3' ? nsec3Salt : '',
        nsec3_iterations: proofType === 'nsec3' ? Number(nsec3Iterations) : 0,
        nsec3_opt_out: proofType === 'nsec3' && nsec3OptOut,
      })
      setInfo(r.data)
      setMsg({ text: 'Denial proof parameters updated and published' })
      onChanged && onChanged()
    } catch (e) { err(e) }
    setBusy(false)
  }

  if (!info) return <p className="text-sm text-muted">{msg ? msg.text : 'Loading…'}</p>
  const rolling = info.keys.length > 1
  const activeKey = info.keys.find(k => k.status === 'active')
  const currentAlgorithm = activeKey?.algorithm || algorithm
  return (
    <div className="space-y-3" data-testid="dnssec-tab">
      {msg && <div role={msg.bad ? 'alert' : 'status'} className={`text-sm px-3.5 py-2.5 rounded-[14px] border ${msg.bad ? 'border-danger-500/30 text-danger-600' : 'border-success-500/25 text-success-700'}`}>{msg.text}</div>}
      <p className="text-sm text-muted">
        Status: <b>{info.enabled ? 'signed' : 'not signed'}</b>
        {info.enabled && <span className="ml-2 text-xs text-muted">{info.next_steps}</span>}
      </p>

      {!info.enabled && canManage && (
        <div className="flex items-end gap-2">
          <label className="text-sm">Algorithm
            <select className="select ml-2" value={algorithm} onChange={e => setAlgorithm(e.target.value)}>
              <option value="ECDSAP256SHA256">ECDSA P-256 (13, recommended)</option>
              <option value="ECDSAP384SHA384">ECDSA P-384 (14)</option>
              <option value="ED25519">Ed25519 (15)</option>
            </select>
          </label>
          <button className="btn-primary btn-sm" disabled={busy} onClick={() => act('enable', { algorithm }, 'DNSSEC enabled - publish the DS record at your registrar')}>Enable DNSSEC</button>
        </div>
      )}
      {!info.enabled && <p className="text-xs text-muted">GeoDNS and DNSSEC cannot be combined on one zone: signed zones are served statically.</p>}

      {rolling && canManage && (
        <label className="text-xs flex items-center gap-2">
          <input type="checkbox" checked={confirmRetireDs} onChange={e => setConfirmRetireDs(e.target.checked)} />
          The replacement DS is published at the registrar and the old DS has expired from caches
        </label>
      )}
      {info.keys.map(k => (
        <div key={k.key_tag} className="border border-line rounded-[14px] p-3 text-xs space-y-1 bg-surface-2/60">
          <div><b>Key {k.key_tag}</b> · {k.algorithm} · {k.status === 'new' ? 'new (rollover)' : k.status}</div>
          {k.ds.map(d => (
            <div key={d.digest_type}>
              <span className="text-muted">DS ({d.digest_name}):</span>
              <code className="block break-all select-all" data-testid={`ds-${d.digest_type}`}>{d.text}</code>
            </div>
          ))}
          <div><span className="text-muted">DNSKEY:</span><code className="block break-all select-all">{k.dnskey}</code></div>
          {rolling && canManage && k.status !== 'new' && <button className="btn-sm btn-ghost" disabled={busy || !confirmRetireDs} title={confirmRetireDs ? '' : 'Confirm the replacement DS is published first'} onClick={async () => { if (await askConfirm({ title: `Retire key ${k.key_tag}?`, message: 'Only do this after the DS for the other key is published and the old DS has expired from caches.', confirmLabel: 'Retire key' })) act('rollover/complete', { retire_key_tag: k.key_tag }, `Key ${k.key_tag} retired`) }}>Retire this key</button>}
        </div>
      ))}

      {info.enabled && canManage && (
        <div className="border-t border-line pt-3 space-y-3" data-testid="dnssec-proof-settings">
          <h3 className="text-sm font-semibold">Denial proof</h3>
          <label className="text-sm">Proof type
            <select className="select ml-2" aria-label="Denial proof type" value={proofType} onChange={e => setProofType(e.target.value)}>
              <option value="nsec">NSEC</option><option value="nsec3">NSEC3</option>
            </select>
          </label>
          {proofType === 'nsec3' && <>
            <label className="block text-sm">NSEC3 salt (hex, up to 32 bytes)
              <input className="input mt-1" aria-label="NSEC3 salt" value={nsec3Salt} onChange={e => setNsec3Salt(e.target.value)} placeholder="empty salt" />
            </label>
            <label className="block text-sm">Hash iterations (0–150)
              <input className="input mt-1" aria-label="NSEC3 iterations" type="number" min="0" max="150" value={nsec3Iterations} onChange={e => setNsec3Iterations(Number(e.target.value))} />
            </label>
            <label className="text-sm flex items-center gap-2"><input type="checkbox" checked={nsec3OptOut} onChange={e => setNsec3OptOut(e.target.checked)} />Enable NSEC3 Opt-Out</label>
          </>}
          <button className="btn-secondary btn-sm" disabled={busy} onClick={saveProof}>Save denial proof</button>
        </div>
      )}

      {info.enabled && canManage && !rolling && (
        <button className="btn-sm btn-ghost" disabled={busy} onClick={() => act('rollover', { algorithm: currentAlgorithm }, 'Rollover started - publish the new DS, then retire the old key')}>Start key rollover</button>
      )}
      {info.enabled && canManage && activeKey && (
        <form className="border-t border-line pt-3 space-y-2" onSubmit={async (event) => {
          event.preventDefault()
          if (busy || !incident.trim()) return
          if (await askConfirm({ title: 'Start emergency rollover?', message: 'Keep both signing keys in service while the registrar publishes the replacement DS and cached DS records expire.', confirmLabel: 'Start emergency rollover' })) {
            await act('rollover', { emergency: { compromised_key_tag: activeKey.key_tag, incident_reference: incident.trim() } }, 'Emergency rollover started. Publish the replacement DS at the registrar.')
          }
        }}>
          <label className="block text-xs">
            Incident reference for key {activeKey.key_tag}
            <input className="input mt-1" required maxLength={200} value={incident} onChange={(event) => setIncident(event.target.value)} />
          </label>
          <button type="submit" className="btn-sm btn-ghost text-danger-500" disabled={busy || !incident.trim()}>Emergency rollover</button>
        </form>
      )}
      {info.enabled && canManage && (
        <div className="border-t border-line pt-3">
          <label className="text-xs flex items-center gap-2">
            <input type="checkbox" checked={confirmDs} onChange={e => setConfirmDs(e.target.checked)} />
            I have removed the DS record at the registrar and it has expired from caches
          </label>
          <button className="btn-sm mt-2 text-danger-500" disabled={busy || !confirmDs} onClick={async () => { if (await askConfirm({ title: 'Disable DNSSEC?', message: 'The zone will be served unsigned. Make sure the DS record is already removed at your registrar.', confirmLabel: 'Disable DNSSEC' })) act('disable', { confirm_ds_removed: true }, 'DNSSEC disabled') }}>Disable DNSSEC</button>
        </div>
      )}
    </div>
  )
}
