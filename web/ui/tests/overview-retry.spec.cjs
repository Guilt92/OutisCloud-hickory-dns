const { test, expect } = require('@playwright/test')

test('customer overview distinguishes unavailable status and retries successfully', async ({ page }) => {
  await page.addInitScript(() => {
    const user = { username: 'customer', role: 'user' }
    localStorage.setItem('token', 'overview-test-token')
    localStorage.setItem('user', JSON.stringify(user))
    localStorage.setItem('auth-storage', JSON.stringify({ state: {
      token: 'overview-test-token', user, isAuthenticated: true,
    }, version: 0 }))
  })
  let requests = 0
  let recovered = false
  await page.route('**/api/v1/overview', route => {
    requests += 1
    if (!recovered) return route.fulfill({ status: 503, json: { error: 'unavailable' } })
    return route.fulfill({ json: {
      zones: [], zones_total: 0, records_total: 0, tenants: [],
    } })
  })
  await page.goto('/user')
  await expect(page.getByText('Zone status unavailable')).toBeVisible()
  await expect(page.getByText('Could not load your zones')).toBeVisible()
  recovered = true
  await page.getByRole('button', { name: 'Retry loading zones' }).click()
  await expect(page.getByText('Add a zone to begin serving DNS')).toBeVisible()
  await expect(page.getByText('No zones yet')).toBeVisible()
  expect(requests).toBeGreaterThanOrEqual(2)
})
