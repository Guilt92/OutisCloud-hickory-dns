const { test, expect } = require('@playwright/test')

const recoveryCode = 'a'.repeat(64)

test('MFA enrollment displays one-time recovery codes and accepts one for disablement', async ({ page }) => {
  await page.addInitScript(() => {
    const user = { username: 'mfa-admin', role: 'admin' }
    localStorage.setItem('token', 'mfa-browser-token')
    localStorage.setItem('user', JSON.stringify(user))
    localStorage.setItem('auth-storage', JSON.stringify({ state: {
      token: 'mfa-browser-token', user, isAuthenticated: true,
    }, version: 0 }))
  })
  let disabledWithRecovery = false
  await page.route('**/api/v1/auth/**', route => {
    const url = new URL(route.request().url())
    if (url.pathname.endsWith('/me')) return route.fulfill({ json: { mfaEnabled: false } })
    if (url.pathname.endsWith('/mfa/setup')) return route.fulfill({ json: {
      secret: 'JBSWY3DPEHPK3PXP', otpauth_url: 'otpauth://totp/OutisCloud:mfa-admin?secret=JBSWY3DPEHPK3PXP',
    } })
    if (url.pathname.endsWith('/mfa/enable')) return route.fulfill({ json: { mfa: 'enabled', recovery_codes: [recoveryCode] } })
    if (url.pathname.endsWith('/mfa/disable')) {
      disabledWithRecovery = route.request().postDataJSON().code === recoveryCode
      return route.fulfill({ json: { mfa: 'disabled' } })
    }
    return route.fulfill({ status: 404, json: { error: 'unknown test endpoint' } })
  })
  await page.goto('/admin/settings')
  await page.getByRole('button', { name: 'Set up' }).click()
  await expect(page.locator('svg title').filter({ hasText: 'Scan to add OutisCloud to an authenticator app' })).toHaveCount(1)
  await page.getByPlaceholder('123456').fill('123456')
  await page.getByRole('button', { name: 'Turn on' }).click()
  const codes = page.getByRole('region', { name: 'One-time recovery codes' })
  await expect(codes).toContainText(recoveryCode)
  await codes.getByRole('button', { name: 'I have saved these codes' }).click()
  await expect(codes).toBeHidden()
  await page.getByLabel('Password to turn off two-factor authentication').fill('test-password')
  await page.getByLabel('Authenticator or recovery code to turn off two-factor authentication').fill(recoveryCode)
  await page.getByRole('button', { name: 'Turn off' }).click()
  await expect.poll(() => disabledWithRecovery).toBe(true)
})

test('login submits a full recovery code after MFA challenge', async ({ page }) => {
  let submitted
  await page.route('**/api/v1/auth/login', route => {
    submitted = route.request().postDataJSON()
    if (!submitted.otp) return route.fulfill({ status: 401, json: { error: 'mfa_required' } })
    return route.fulfill({ json: { token: 'recovery-session-token', refresh_token: 'recovery-refresh-token' } })
  })
  await page.route('**/api/v1/auth/me', route => route.fulfill({ json: { username: 'mfa-user', role: 'user' } }))
  await page.goto('/login')
  await page.getByLabel('Username').fill('mfa-user')
  await page.getByLabel('Password', { exact: true }).fill('test-password')
  await page.getByRole('button', { name: 'Sign in' }).click()
  await page.getByLabel('Authentication or recovery code').fill(recoveryCode)
  await page.getByRole('button', { name: 'Sign in' }).click()
  await expect.poll(() => submitted?.otp).toBe(recoveryCode)
  await expect(page).toHaveURL(/\/user/)
})
