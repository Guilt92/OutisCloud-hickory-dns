import React from 'react'
import { QRCodeSVG } from 'qrcode.react'
import api from '../api/client'

// Two-factor authentication (TOTP) enrolment for the signed-in user.
export default function MfaCard() {
  const [enabled, setEnabled] = React.useState(null)
  const [setup, setSetup] = React.useState(null)
  const [recoveryCodes, setRecoveryCodes] = React.useState([])
  const [code, setCode] = React.useState('')
  const [password, setPassword] = React.useState('')
  const [msg, setMsg] = React.useState(null)
  const err = (e) => setMsg({ bad: true, text: e.response?.data?.error || e.message })

  React.useEffect(() => {
    api.get('/api/v1/auth/me').then(r => setEnabled(!!r.data?.mfaEnabled)).catch(() => setEnabled(false))
  }, [])

  const start = async () => { setMsg(null); setRecoveryCodes([]); try { setSetup((await api.post('/api/v1/auth/mfa/setup', {})).data) } catch (e) { err(e) } }
  const enable = async () => {
    setMsg(null)
    try { const result = await api.post('/api/v1/auth/mfa/enable', { code }); setRecoveryCodes(result.data?.recovery_codes || []); setEnabled(true); setSetup(null); setCode(''); setMsg({ text: 'Two-factor authentication is on. Save your recovery codes now; they will not be shown again.' }) } catch (e) { err(e) }
  }
  const disable = async () => {
    setMsg(null)
    try { await api.post('/api/v1/auth/mfa/disable', { code, password }); setEnabled(false); setRecoveryCodes([]); setCode(''); setPassword(''); setMsg({ text: 'Two-factor authentication is off' }) } catch (e) { err(e) }
  }

  return (
    <div className="card p-5 space-y-3">
      <h3 className="font-semibold text-ink">Two-factor authentication</h3>
      {msg && <div role={msg.bad ? 'alert' : 'status'} className={`text-sm px-3.5 py-2.5 rounded-[14px] border ${msg.bad ? 'border-danger-500/30 text-danger-600' : 'border-success-500/25 text-success-700'}`}>{msg.text}</div>}
      {enabled === null && <p className="text-sm text-muted">Loading…</p>}
      {enabled === false && !setup && (
        <><p className="text-sm text-muted">Protect your account with an authenticator app (TOTP).</p>
          <button className="btn-primary" onClick={start}>Set up</button></>
      )}
      {setup && (
        <div className="space-y-2 text-sm">
          <p>Add this key to your authenticator app, then enter the 6-digit code to confirm:</p>
          <div className="inline-block rounded-[12px] border border-line bg-white p-3">
            <QRCodeSVG value={setup.otpauth_url} size={176} level="M" title="Scan to add OutisCloud to an authenticator app" />
          </div>
          <pre className="bg-surface-2 border border-line p-2.5 rounded-[12px] select-all break-all font-mono text-xs">{setup.secret}</pre>
          <a className="text-ink underline underline-offset-2 break-all" href={setup.otpauth_url}>{setup.otpauth_url}</a>
          <div className="flex gap-2"><input className="input w-32" inputMode="numeric" maxLength={6} placeholder="123456" value={code} onChange={e => setCode(e.target.value.replace(/\D/g, ''))} />
            <button className="btn-primary" onClick={enable} disabled={code.length !== 6}>Turn on</button></div>
        </div>
      )}
      {enabled === true && (
        <div className="space-y-2 text-sm">
          <p className="text-success-600">Enabled. Sign-in requires a code.</p>
          {recoveryCodes.length > 0 && <div role="region" aria-label="One-time recovery codes" className="border border-line rounded-[12px] p-3">
            <p className="font-medium">Save these one-time recovery codes. Each code works once and cannot be viewed again.</p>
            <ul className="mt-2 grid gap-1 sm:grid-cols-2 font-mono text-xs break-all">{recoveryCodes.map(item => <li key={item}>{item}</li>)}</ul>
            <button type="button" className="btn-secondary mt-3" onClick={() => setRecoveryCodes([])}>I have saved these codes</button>
          </div>}
          <div className="flex gap-2 flex-wrap">
            <input className="input w-48" type="password" aria-label="Password to turn off two-factor authentication" placeholder="password" value={password} onChange={e => setPassword(e.target.value)} />
            <input className="input w-48" inputMode="text" maxLength={64} aria-label="Authenticator or recovery code to turn off two-factor authentication" placeholder="authenticator or recovery code" value={code} onChange={e => setCode(e.target.value.replace(/[^0-9a-f]/gi, ''))} />
            <button className="btn-secondary" onClick={disable} disabled={!((code.length === 6 && /^\d{6}$/.test(code)) || (code.length === 64 && /^[0-9a-f]{64}$/i.test(code))) || !password}>Turn off</button>
          </div>
        </div>
      )}
    </div>
  )
}
