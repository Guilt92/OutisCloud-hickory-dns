import React from 'react'
import { apiErrorMessage } from '../../api/errors'
import { motion } from 'framer-motion'
import api from '../../api/client'
import { Link } from 'react-router-dom'
import { useAuthStore } from '../../store'
import { Globe, Plus, Search, Edit2, Trash2, RefreshCw, CheckSquare, Square, Copy } from 'lucide-react'
import ZoneTools from '../../components/ZoneTools'
import TransferZone from '../../components/TransferZone'
import Notifications from '../../components/Notifications'
import { useFormValidation, validators, FormField } from '../../hooks/useFormValidation'
import { useServerPagination, PaginationControls } from '../../hooks/useAdvancedUI'
import { useConfirm, SkeletonRows } from '../../components/ui'

export default function Zones(){
  const askConfirm = useConfirm()
  const { user } = useAuthStore()
  const canWrite = user?.role !== 'viewer'          // viewers are read-only
  const [toolsZone, setToolsZone] = React.useState(null)
  const [transferZone, setTransferZone] = React.useState(null)
  const [cloneZone, setCloneZone] = React.useState(null)
  const [cloneDomain, setCloneDomain] = React.useState('')
  const [tagFilter, setTagFilter] = React.useState('')
  const paged = useServerPagination(api, '/api/v1/zones', { pageSize: 10, extraParams: tagFilter.trim() ? { tag: tagFilter.trim() } : {} })
  const zones = paged.items
  const loading = paged.loading
  const notify = React.useContext(Notifications)
  const notifyRef = React.useRef(notify)
  notifyRef.current = notify
  const { values, errors, bind, setFieldValue } = useFormValidation(
    { domain: '' },
    (vals) => ({ domain: validators.domain(vals.domain) })
  )
  const [secondary, setSecondary] = React.useState(false)
  const [secondaryMasters, setSecondaryMasters] = React.useState('')
  const [geodnsEnabled, setGeodnsEnabled] = React.useState(false)
  const [templates, setTemplates] = React.useState([])
  const [templateId, setTemplateId] = React.useState('')
  const [templateVariables, setTemplateVariables] = React.useState({})
  const [editingZone, setEditingZone] = React.useState(null)
  const [editDomain, setEditDomain] = React.useState('')
  const [editDescription, setEditDescription] = React.useState('')
  const [editTags, setEditTags] = React.useState('')
  const [editGeodns, setEditGeodns] = React.useState(false)
  const [zoneNameservers, setZoneNameservers] = React.useState({})
  const [creating, setCreating] = React.useState(false)

  const pagination = paged.pagination

  const load = paged.reload

  // All zones use the same enabled authoritative nameservers; fetch once.
  React.useEffect(() => {
    let cancelled = false
    api.get('/api/v1/nameservers')
      .then((res) => {
        if (cancelled) return
        const names = (res.data || []).filter((ns) => ns.enabled !== false).map((ns) => ns.hostname)
        const map = {}
        for (const zone of zones) map[zone.id] = names
        setZoneNameservers(map)
      })
      .catch((e) => { if (!cancelled) console.error('Error loading nameservers', e) })
    return () => { cancelled = true }
  }, [zones])
  React.useEffect(() => { if (paged.error) notifyRef.current?.error(paged.error.response?.data?.error || paged.error.message || 'Failed to load zones') }, [paged.error])

  React.useEffect(() => {
    const token = localStorage.getItem('token')
    if (token) api.setToken(token)
  }, [])

  React.useEffect(() => {
    let cancelled = false
    api.get('/api/v1/zone-templates')
      .then((res) => { if (!cancelled) setTemplates(Array.isArray(res.data) ? res.data : []) })
      .catch((err) => { if (!cancelled) notifyRef.current?.error(apiErrorMessage(err, 'Failed to load zone templates')) })
    return () => { cancelled = true }
  }, [])

  const handleCreateSubmit = async (e) => {
    e.preventDefault()
    if (creating) return
    if (!values.domain || values.domain.trim() === '') {
      notify?.error('Please enter a domain name')
      return
    }
    const domainRegex = /^[a-zA-Z0-9][a-zA-Z0-9.-]*\.[a-zA-Z]{2,}$/
    if (!domainRegex.test(values.domain.trim())) {
      notify?.error('Please enter a valid domain name (e.g., example.com)')
      return
    }
    setCreating(true)
    try {
      const domain = values.domain.trim().endsWith('.') ? values.domain.trim() : values.domain.trim() + '.'
      const response = await api.post('/api/v1/zones', {
        domain,
        geodns_enabled: !secondary && geodnsEnabled,
        ...(secondary ? { secondary_masters: secondaryMasters.split(/[,\s]+/).filter(Boolean) }
          : templateId ? { template_id: templateId, template_variables: templateVariables } : {}),
      })
      setFieldValue('domain', '')
      setSecondary(false)
      setSecondaryMasters('')
      setGeodnsEnabled(false)
      setTemplateId('')
      setTemplateVariables({})
      load()
      const nsList = response.data?.nameservers
      notify?.success(secondary ? `Secondary zone ${domain} configured. Waiting for the first transfer.` : nsList?.length ? `Zone ${domain} created! Nameservers: ${nsList.join(', ')}` : `Zone ${domain} created`)
    } catch (err) {
      notify?.error(apiErrorMessage(err, 'Error creating zone'))
    } finally {
      setCreating(false)
    }
  }

  const startEdit = (zone) => {
    setEditingZone(zone)
    setEditDomain(zone.domain)
    setEditDescription(zone.description || '')
    setEditTags((zone.tags || []).join(', '))
    setEditGeodns(zone.geodns_enabled || false)
  }

  const cancelEdit = () => {
    setEditingZone(null)
    setEditDomain('')
    setEditDescription('')
    setEditTags('')
  }

  const saveEdit = async () => {
    if (!editDomain || validators.domain(editDomain)) {
      notify?.error('Invalid domain')
      return
    }
    try {
      const domain = editDomain.endsWith('.') ? editDomain : editDomain + '.'
      await api.put(`/api/v1/zones/${editingZone.id}`, { domain, geodns_enabled: editGeodns })
      await api.put(`/api/v1/zones/${editingZone.id}/metadata`, {
        description: editDescription,
        tags: editTags.split(',').map(t => t.trim()).filter(Boolean),
      })
      notify?.success('Zone updated')
      cancelEdit()
      load()
    } catch (e) {
      notify?.error(e.response?.data?.error || e.message || 'Error updating zone')
    }
  }

  const deleteZone = async (zone) => {
    if (!(await askConfirm({ title: `Delete ${zone.domain}?`, message: 'The zone and all of its records are removed and stop being served. This cannot be undone.', confirmLabel: 'Delete zone' }))) return
    try {
      await api.delete(`/api/v1/zones/${zone.id}`)
      notify?.success('Zone deleted')
      if (editingZone?.id === zone.id) cancelEdit()
      load()
    } catch (e) {
      notify?.error(e.response?.data?.error || e.message || 'Error deleting zone')
    }
  }

  const startClone = (zone) => {
    setCloneZone(zone)
    setCloneDomain('')
  }

  const submitClone = async () => {
    const domain = cloneDomain.trim().replace(/\.$/, '')
    if (!domain || validators.domain(domain)) {
      notify?.error('Please enter a valid target domain')
      return
    }
    try {
      await api.post(`/api/v1/zones/${cloneZone.id}/clone`, { domain })
      notify?.success(`Cloned to ${domain}`)
      setCloneZone(null)
      setCloneDomain('')
      load()
    } catch (e) {
      notify?.error(apiErrorMessage(e, 'Error cloning zone'))
    }
  }

  const toggleZoneGeo = async (zone) => {
    try {
      await api.put(`/api/v1/zones/${zone.id}`, { geodns_enabled: !zone.geodns_enabled })
      load()
    } catch (e) {
      notify?.error(e.response?.data?.error || e.message || 'Failed to update zone')
    }
  }

  const toggleZoneEcs = async (zone) => {
    try {
      await api.put(`/api/v1/zones/${zone.id}`, { ecs_enabled: !zone.ecs_enabled })
      notify?.success(`EDNS Client Subnet ${!zone.ecs_enabled ? 'enabled' : 'disabled'} for ${zone.domain}`)
      load()
    } catch (e) {
      notify?.error(e.response?.data?.error || e.message || 'Failed to update zone')
    }
  }

  return (
    <div className="page">
      {/* Header */}
      <div className="section-header">
        <div className="flex items-center gap-3">
          <div className="icon-box">
            <Globe className="w-5 h-5" />
          </div>
          <div>
            <h1 className="section-title">Zones</h1>
            <p className="section-desc">Manage DNS zones and domain delegation</p>
          </div>
        </div>
      </div>

      {/* Create / Edit Card */}
      {canWrite && <motion.div
        initial={{ opacity: 0, y: 8 }}
        animate={{ opacity: 1, y: 0 }}
        className="card"
      >
        <div className="p-5">
          {!editingZone ? (
            <form aria-label="Create DNS zone" onSubmit={handleCreateSubmit} className="flex flex-col lg:flex-row lg:items-end gap-4">
              <div className="flex-1 max-w-md">
                <FormField label="Domain" error={errors.domain} htmlFor="create-zone-domain">
                  <input
                    id="create-zone-domain"
                    className="input"
                    placeholder="example.com"
                    {...bind('domain')}
                  />
                </FormField>
              </div>
              {user?.role === 'admin' && (
                <label className="label">
                  Zone type
                  <select className="input" value={secondary ? 'secondary' : 'primary'} onChange={(event) => setSecondary(event.target.value === 'secondary')}>
                    <option value="primary">Primary</option>
                    <option value="secondary">Secondary</option>
                  </select>
                </label>
              )}
              {secondary ? (
                <FormField label="Primary endpoints" htmlFor="create-secondary-masters">
                  <input id="create-secondary-masters" className="input" placeholder="192.0.2.10:53" value={secondaryMasters} required onChange={(event) => setSecondaryMasters(event.target.value)} />
                </FormField>
              ) : <>
              <div className="flex items-center gap-3 pb-0.5">
                <label className="flex items-center gap-2 text-sm text-ink/80 cursor-pointer select-none">
                  <input
                    type="checkbox"
                    checked={geodnsEnabled}
                    onChange={e => setGeodnsEnabled(e.target.checked)}
                    className="w-4 h-4 rounded border-line text-primary-600 focus:ring-primary-500"
                  />
                  GeoDNS
                </label>
              </div>
              <div className="flex-1 min-w-48">
                <label className="label" htmlFor="zone-template">Template</label>
                <select
                  id="zone-template"
                  className="input"
                  value={templateId}
                  onChange={(e) => { setTemplateId(e.target.value); setTemplateVariables({}) }}
                >
                  <option value="">No template</option>
                  {templates.map((template) => <option key={template.id} value={template.id}>{template.name}</option>)}
                </select>
              </div>
              {templates.find((template) => template.id === templateId)?.variables.map((variable) => (
                <div className="flex-1 min-w-48" key={variable.name}>
                  <FormField label={variable.label} htmlFor={`zone-template-${variable.name}`}>
                    <input
                      id={`zone-template-${variable.name}`}
                      className="input"
                      type={variable.input === 'ipv4' || variable.input === 'ipv6' ? 'text' : 'text'}
                      inputMode={variable.input === 'ipv4' || variable.input === 'ipv6' ? 'decimal' : undefined}
                      required={variable.required}
                      aria-label={variable.label}
                      value={templateVariables[variable.name] || ''}
                      onChange={(e) => setTemplateVariables((current) => ({ ...current, [variable.name]: e.target.value }))}
                    />
                  </FormField>
                </div>
              ))}
              </>}
              <div className="flex flex-wrap items-center gap-2 pb-0.5">
                <button
                  type="submit"
                  className="btn-primary whitespace-nowrap"
                  disabled={creating}
                >
                  {creating ? <RefreshCw className="w-4 h-4 animate-spin" /> : <Plus className="w-4 h-4" />}
                  {creating ? 'Creating...' : 'Create Zone'}
                </button>
              </div>
            </form>
          ) : (
            <div className="flex flex-col lg:flex-row lg:items-end gap-4">
              <div className="flex-1 max-w-md">
                <div className="space-y-2">
                  <FormField label="Domain">
                    <input className="input" value={editDomain} onChange={e => setEditDomain(e.target.value)} />
                  </FormField>
                  <FormField label="Description">
                    <input className="input" value={editDescription} onChange={e => setEditDescription(e.target.value)} placeholder="What is this zone for?" />
                  </FormField>
                  <FormField label="Tags (comma separated)">
                    <input className="input" value={editTags} onChange={e => setEditTags(e.target.value)} placeholder="prod, customer" />
                  </FormField>
                </div>
              </div>
              <div className="flex items-center gap-3 pb-0.5">
                <label className="flex items-center gap-2 text-sm text-ink/80 cursor-pointer select-none">
                  <input
                    type="checkbox"
                    checked={editGeodns}
                    onChange={e => setEditGeodns(e.target.checked)}
                    className="w-4 h-4 rounded border-line text-primary-600 focus:ring-primary-500"
                  />
                  GeoDNS
                </label>
              </div>
              <div className="flex items-center gap-2 pb-0.5">
                <button className="btn-success" onClick={saveEdit}>
                  <CheckSquare className="w-4 h-4" />
                  Save
                </button>
                <button className="btn-secondary" onClick={cancelEdit}>
                  Cancel
                </button>
              </div>
            </div>
          )}
        </div>
      </motion.div>}

      {/* Search and tag filter */}
      <div>
       <div className="flex flex-col sm:flex-row gap-2">
        <div className="relative flex-1">
          <Search className="absolute left-3.5 top-1/2 -translate-y-1/2 w-4 h-4 text-muted pointer-events-none" />
          <input
            type="text"
            placeholder="Search zones by domain..."
            value={paged.query}
            onChange={(e) => paged.setQuery(e.target.value)}
            className="input pl-10"
          />
        </div>
        <input
          type="text"
          placeholder="Filter by tag"
          aria-label="Filter zones by tag"
          value={tagFilter}
          onChange={(e) => setTagFilter(e.target.value)}
          className="input sm:max-w-[12rem]"
        />
       </div>
        {paged.total > 0 && (
          <p className="text-xs text-muted mt-1.5">
            {paged.total} zone{paged.total !== 1 ? 's' : ''} found
          </p>
        )}
      </div>

      {/* Table */}
      <div className="card overflow-hidden">
        <div className="overflow-x-auto" tabIndex={0} role="region" aria-label="Scrollable table">
          <table className="table">
            <thead>
              <tr>
                <th>Domain</th>
                <th>Nameservers</th>
                <th>Created</th>
                <th>Type</th>
                <th>GeoDNS</th>
                <th className="text-right">Actions</th>
              </tr>
            </thead>
            <tbody>
              {loading ? (
                <SkeletonRows rows={5} cols={6} />
              ) : pagination.currentItems.length > 0 ? (
                pagination.currentItems.map(z => (
                  <React.Fragment key={z.id}>
                    <tr>
                      <td className="font-medium text-ink">
                        {z.domain}
                        {z.description && <span className="block text-xs font-normal text-muted">{z.description}</span>}
                        {(z.tags || []).length > 0 && <span className="block text-xs font-normal text-muted">{(z.tags || []).join(', ')}</span>}
                        {user?.role === 'admin' && <span data-testid={`zone-tenant-${z.domain}`} className="block text-xs font-normal text-muted">{z.tenant_name ? `Tenant: ${z.tenant_name}` : 'Platform zone'}</span>}
                        {z.status === 'pending' && <span className="badge badge-warning ml-2">pending verification</span>}
                        {z.access && z.access !== 'admin' && z.access !== 'owner' && <span className="badge badge-info ml-2">shared: {z.access}</span>}
                      </td>
                      <td>
                        <div className="flex flex-col gap-0.5">
                          {zoneNameservers[z.id] ? (
                            zoneNameservers[z.id].length > 0 ? (
                              zoneNameservers[z.id].map((ns, i) => (
                                <span key={i} className="text-xs text-muted font-mono">{ns}</span>
                              ))
                            ) : (
                              <span className="text-xs text-muted italic">No NS records</span>
                            )
                          ) : (
                            <span className="text-xs text-muted animate-pulse">Loading…</span>
                          )}
                        </div>
                      </td>
                      <td className="text-sm text-muted">
                        {z.created_at ? new Date(z.created_at).toLocaleDateString() : 'N/A'}
                      </td>
                      <td>
                        <span className={`badge ${z.zone_type === 'secondary' ? 'badge-warning' : 'badge-primary'}`}>
                          {z.zone_type || 'primary'}
                        </span>
                      </td>
                      <td>
                        <button
                          disabled={z.zone_type === 'secondary' || !canWrite || z.access === 'viewer'}
                          onClick={() => toggleZoneGeo(z)}
                          className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium transition-colors ${
                            z.geodns_enabled
                              ? 'bg-success-100 text-success-700 dark:bg-success-900/30 dark:text-success-400'
                              : 'bg-gray-100 text-muted dark:bg-gray-700 dark:text-muted'
                          }`}
                        >
                          {z.geodns_enabled ? <CheckSquare className="w-3 h-3" /> : <Square className="w-3 h-3" />}
                          {z.geodns_enabled ? 'Enabled' : 'Disabled'}
                        </button>
                        {z.geodns_enabled && (
                          <button
                            data-testid={`ecs-toggle-${z.domain}`}
                            title="Use the EDNS Client Subnet sent by recursive resolvers to pick the GeoDNS answer"
                            disabled={!canWrite || z.access === 'viewer'}
                            onClick={() => toggleZoneEcs(z)}
                            className={`mt-1 inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium transition-colors ${
                              z.ecs_enabled
                                ? 'bg-primary-100 text-primary-700 dark:bg-primary-900/30 dark:text-primary-400'
                                : 'bg-gray-100 text-muted dark:bg-gray-700 dark:text-muted'
                            }`}
                          >
                            {z.ecs_enabled ? <CheckSquare className="w-3 h-3" /> : <Square className="w-3 h-3" />}
                            ECS {z.ecs_enabled ? 'on' : 'off'}
                          </button>
                        )}
                      </td>
                      <td className="text-right">
                        <div className="flex items-center justify-end gap-1">
                          {z.zone_type !== 'secondary' && <Link
                            to={`${user?.role === 'admin' ? '/admin' : '/user'}/zones/${z.id}/records`}
                            className="btn-sm btn-ghost"
                          >
                            Records
                          </Link>}
                          {z.zone_type !== 'secondary' && (z.access === 'admin' || z.access === 'owner') && canWrite && (
                            <button onClick={() => startClone(z)} aria-label={`Clone ${z.domain}`} className="btn-sm btn-ghost"><Copy className="w-3.5 h-3.5" /></button>
                          )}
                          <button onClick={() => setToolsZone(z)} aria-label={`Manage ${z.domain}`} className="btn-sm btn-ghost">Manage</button>
                          {user?.role === 'admin' && <button onClick={() => setTransferZone(z)} aria-label={`Transfer ${z.domain}`} className="btn-sm btn-ghost">Transfer</button>}
                          {(z.access === 'admin' || z.access === 'owner') && canWrite && (
                            <>
                              {z.zone_type !== 'secondary' && <button onClick={() => startEdit(z)} aria-label={`Edit ${z.domain}`} className="btn-sm btn-ghost">
                                <Edit2 className="w-3.5 h-3.5" />
                              </button>}
                              <button onClick={() => deleteZone(z)} aria-label={`Delete ${z.domain}`} className="btn-sm text-danger-500 hover:bg-danger-500/[0.07] rounded-[14px] transition-colors">
                                <Trash2 className="w-3.5 h-3.5" />
                              </button>
                            </>
                          )}
                        </div>
                      </td>
                    </tr>
                  </React.Fragment>
                ))
              ) : (
                <tr>
                  <td colSpan="6" className="text-center text-muted py-12">
                    <Globe className="w-12 h-12 mx-auto mb-3 text-muted/40" />
                    <p className="font-medium text-muted mb-1">No zones found</p>
                    <p className="text-sm">Create a zone to get started.</p>
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
        <div className="px-5 py-3 border-t border-line">
          <PaginationControls pagination={pagination} />
        </div>
      </div>
      {cloneZone && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-4" role="dialog" aria-modal="true" aria-label={`Clone ${cloneZone.domain}`}>
          <div className="bg-surface rounded-2xl border border-line p-5 w-full max-w-md space-y-3">
            <h2 className="font-semibold">Clone {cloneZone.domain}</h2>
              <p className="text-sm text-muted">Copies records and safe zone settings. DNSSEC keys are never copied or enabled.</p>
            <label className="form-label" htmlFor="clone-domain">New domain</label>
            <input id="clone-domain" className="input" value={cloneDomain} onChange={e => setCloneDomain(e.target.value)} placeholder="copy.example.com" autoFocus />
            <div className="flex justify-end gap-2">
              <button className="btn-ghost" onClick={() => setCloneZone(null)}>Cancel</button>
              <button className="btn-primary" disabled={!cloneDomain.trim()} onClick={submitClone}>Clone zone</button>
            </div>
          </div>
        </div>
      )}
      {transferZone && <TransferZone zone={transferZone} onClose={() => setTransferZone(null)} onDone={load} />}
      {toolsZone && <ZoneTools zone={toolsZone} onClose={() => setToolsZone(null)} onChanged={load} />}
    </div>
  )
}
