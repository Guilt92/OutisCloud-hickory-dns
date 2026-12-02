const { test, expect } = require('@playwright/test')

test('customer analytics charts expose the same values in keyboard-openable tables', async ({ page }) => {
  await page.addInitScript(() => {
    const user = { username: 'chart-customer', role: 'user' }
    localStorage.setItem('token', 'chart-test-token')
    localStorage.setItem('user', JSON.stringify(user))
    localStorage.setItem('auth-storage', JSON.stringify({ state: {
      token: 'chart-test-token', user, isAuthenticated: true,
    }, version: 0 }))
  })
  await page.route('**/api/v1/analytics/tenant**', route => route.fulfill({ json: {
    total_queries: 12, retention_days: 30,
    series: [
      { ts: '2026-12-02T00:00:00Z', queries: 5, failed: 1 },
      { ts: '2026-12-02T01:00:00Z', queries: 7, failed: 0 },
    ],
    usage: [
      { ts: '2026-12-02T00:00:00Z', zones: 2, records: 10 },
      { ts: '2026-12-02T01:00:00Z', zones: 3, records: 11 },
    ],
    zones: [{ domain: 'customer.example', queries: 12, failed: 1 }],
    breakdown: { qtypes: [{ qtype: 'A', queries: 12 }], countries: [] },
  } }))
  await page.goto('/user/analytics')
  const history = page.getByRole('region', { name: 'Query history' })
  await history.getByText('View query history as a table').click()
  const queries = history.getByRole('table', { name: 'Queries and failed answers over time' })
  await expect(queries.getByRole('row')).toHaveCount(3)
  await expect(queries.getByRole('row').nth(1)).toContainText('5')
  await expect(queries.getByRole('row').nth(1)).toContainText('1')
  await history.getByText('View zone and record usage as a table').click()
  const usage = history.getByRole('table', { name: 'Zone and record counts over time' })
  await expect(usage.getByRole('row')).toHaveCount(3)
  await expect(usage.getByRole('row').nth(2)).toContainText('11')
})
