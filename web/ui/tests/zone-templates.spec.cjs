const { test, expect } = require('@playwright/test')

test('zone template form validates variables and submits a web template', async ({ page }) => {
  let submitted
  await page.addInitScript(() => {
    localStorage.setItem('token', 'ui-template-token')
    localStorage.setItem('user', JSON.stringify({ username: 'template-admin', role: 'admin' }))
    localStorage.setItem('auth-storage', JSON.stringify({ state: {
      token: 'ui-template-token', user: { username: 'template-admin', role: 'admin' }, isAuthenticated: true,
    }, version: 0 }))
  })
  await page.route('**/api/v1/zone-templates', (route) => route.fulfill({ status: 200, json: [
    { id: 'web', name: 'Web site', variables: [
      { name: 'ipv4', label: 'IPv4 address', input: 'ipv4', required: true },
      { name: 'ipv6', label: 'IPv6 address', input: 'ipv6', required: false },
    ] },
  ] }))
  await page.route('**/api/v1/nameservers', (route) => route.fulfill({ status: 200, json: [] }))
  await page.route('**/api/v1/zones**', async (route) => {
    if (route.request().method() === 'POST') {
      submitted = route.request().postDataJSON()
      await route.fulfill({ status: 201, json: { id: 'new-zone', nameservers: [] } })
    } else {
      await route.fulfill({ status: 200, headers: { 'x-total-count': '0' }, json: [] })
    }
  })

  await page.goto('/admin/zones')
  await page.getByLabel('Domain').fill('template.example')
  await page.getByLabel('Template').selectOption('web')
  await expect(page.getByLabel('IPv4 address')).toBeVisible()
  await page.getByLabel('IPv4 address').fill('192.0.2.10')
  await page.getByLabel('IPv6 address').fill('2001:db8::10')
  await page.getByLabel('IPv4 address').press('Enter')
  await expect.poll(() => submitted).toMatchObject({
    domain: 'template.example.',
    template_id: 'web',
    template_variables: { ipv4: '192.0.2.10', ipv6: '2001:db8::10' },
  })
})

test('zone history diff renders revision setting changes', async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem('token', 'ui-template-token')
    localStorage.setItem('user', JSON.stringify({ username: 'template-admin', role: 'admin' }))
    localStorage.setItem('auth-storage', JSON.stringify({ state: {
      token: 'ui-template-token', user: { username: 'template-admin', role: 'admin' }, isAuthenticated: true,
    }, version: 0 }))
  })
  await page.route('**/api/v1/nameservers', (route) => route.fulfill({ status: 200, json: [] }))
  await page.route('**/api/v1/zones/ui-history-zone/members', (route) => route.fulfill({ status: 200, json: [] }))
  await page.route('**/api/v1/zones/ui-history-zone/revisions', (route) => route.fulfill({ status: 200, json: [
    { id: 'revision-1', domain: 'history.example', reason: 'zone updated', user: 'admin', created_at: '2026-01-01T00:00:00Z', record_count: 3 },
  ] }))
  await page.route('**/api/v1/zones/ui-history-zone/revisions/revision-1/diff', (route) => route.fulfill({ status: 200, json: {
    added: [{ name: 'www', record_type: 'A', value: '192.0.2.10' }], removed: [], changed: [],
    settings_changed: {
      from: { domain: 'history.example', geodns_enabled: false, ecs_enabled: false, tags: [] },
      to: { domain: 'history.example', geodns_enabled: true, ecs_enabled: false, tags: [] },
    },
  } }))
  await page.route('**/api/v1/zones**', (route) => {
    const path = new URL(route.request().url()).pathname
    if (path.endsWith('/revisions/revision-1/diff')) {
      return route.fulfill({ status: 200, json: {
        added: [{ name: 'www', record_type: 'A', value: '192.0.2.10' }], removed: [], changed: [],
        settings_changed: {
          from: { domain: 'history.example', geodns_enabled: false, ecs_enabled: false, tags: [] },
          to: { domain: 'history.example', geodns_enabled: true, ecs_enabled: false, tags: [] },
        },
      } })
    }
    if (path.endsWith('/members')) return route.fulfill({ status: 200, json: [] })
    if (path.endsWith('/revisions')) return route.fulfill({ status: 200, json: [
      { id: 'revision-1', domain: 'history.example', reason: 'zone updated', user: 'admin', created_at: '2026-01-01T00:00:00Z', record_count: 3 },
    ] })
    return route.fulfill({ status: 200, headers: { 'x-total-count': '1' }, json: [{
      id: 'ui-history-zone', domain: 'history.example', status: 'active', zone_type: 'primary',
      access: 'owner', geodns_enabled: false, ecs_enabled: false, tags: [],
    }] })
  })

  await page.goto('/admin/zones')
  await page.getByRole('button', { name: 'Manage history.example' }).click()
  await page.getByRole('button', { name: 'History', exact: true }).click()
  await page.getByRole('button', { name: 'Diff' }).click()
  await expect(page.getByRole('heading', { name: 'Zone settings' })).toBeVisible()
  await expect(page.getByText('+ www A 192.0.2.10')).toBeVisible()
  await expect(page.getByText('geodns_enabled: false → true')).toBeVisible()
})

test('admin provisions a secondary and updates its primary endpoint', async ({ page }) => {
  let created
  let updated
  let promoted
  const zone = { id: 'ui-transfer-zone', domain: 'transfer.example', zone_type: 'secondary',
    status: 'active', access: 'admin', geodns_enabled: false, tags: [] }
  await page.addInitScript(() => {
    const user = { username: 'transfer-admin', role: 'admin' }
    localStorage.setItem('token', 'ui-transfer-token')
    localStorage.setItem('user', JSON.stringify(user))
    localStorage.setItem('auth-storage', JSON.stringify({ state: {
      token: 'ui-transfer-token', user, isAuthenticated: true,
    }, version: 0 }))
  })
  await page.route('**/api/v1/nameservers', (route) => route.fulfill({ json: [] }))
  await page.route('**/api/v1/zone-templates', (route) => route.fulfill({ json: [] }))
  await page.route('**/api/v1/zones**', (route) => {
    const path = new URL(route.request().url()).pathname
    const method = route.request().method()
    if (path.endsWith('/secondary/promote')) {
      promoted = route.request().postDataJSON()
      return route.fulfill({ status: 202, json: { zone_type: 'primary', publication_pending: false } })
    }
    if (method === 'POST') {
      created = route.request().postDataJSON()
      return route.fulfill({ status: 201, json: { id: zone.id, secondary_pending_transfer: true } })
    }
    if (method === 'PUT') {
      updated = route.request().postDataJSON()
      return route.fulfill({ status: 202, json: { publication_pending: false } })
    }
    if (path.endsWith(zone.id)) {
      return route.fulfill({ json: { data: { secondary: {
        masters: updated?.secondary_masters || created.secondary_masters, has_transfer: !!updated, serial: updated ? 42 : null,
        snapshot_status: updated ? { expired: true, expires_at: '2023-11-14T22:13:20Z' } : null,
        replica_observations: updated ? [{
          replica: 'secondary-a', last_success_at: 1700000000, history: [
            { attempted_at: 1700000001, outcome: 'failed', duration_ms: 41, peer: '192.0.2.10:53', error: 'Transfer denied' },
            { attempted_at: 1700000000, outcome: 'installed', duration_ms: 33, peer: '192.0.2.20:53' },
          ],
        }] : [],
      } } } })
    }
    if (path.endsWith('members') || path.endsWith('revisions')) return route.fulfill({ json: [] })
    return route.fulfill({ headers: { 'x-total-count': created ? '1' : '0' }, json: created ? [zone] : [] })
  })
  await page.goto('/admin/zones')
  await page.getByLabel('Domain', { exact: true }).fill(zone.domain)
  await page.getByLabel('Zone type').selectOption('secondary')
  await page.getByLabel('Primary endpoints').fill('192.0.2.10:5353')
  await page.getByRole('button', { name: 'Create Zone', exact: true }).click()
  await expect.poll(() => created).toMatchObject({
    domain: 'transfer.example.', geodns_enabled: false, secondary_masters: ['192.0.2.10:5353'],
  })
  await page.getByRole('button', { name: 'Manage transfer.example' }).click()
  await expect(page.getByText('Waiting for the first successful transfer.')).toBeVisible()
  await page.getByLabel('Primary endpoints').fill('192.0.2.20:53')
  await page.getByRole('button', { name: 'Save endpoints' }).click()
  await expect.poll(() => updated).toEqual({ secondary_masters: ['192.0.2.20:53'] })
  await expect(page.getByText('Transfer snapshot expired', { exact: false })).toBeVisible()
  await expect(page.getByText('Transfer denied')).toBeVisible()
  await page.getByLabel('Filter transfer history').fill('192.0.2.20')
  await expect(page.getByText('Transfer denied')).toHaveCount(0)
  await expect(page.getByText('installed · 33 ms', { exact: false })).toBeVisible()
  const promote = page.getByRole('button', { name: 'Promote to primary', exact: true })
  await expect(promote).toBeDisabled()
  await page.getByLabel('The former primary is fenced and cannot accept zone writes').check()
  await promote.click()
  await page.getByRole('button', { name: 'Confirm promotion', exact: true }).click()
  await expect.poll(() => promoted).toEqual({ expected_serial: 42, confirm_primary_fenced: true })
})
