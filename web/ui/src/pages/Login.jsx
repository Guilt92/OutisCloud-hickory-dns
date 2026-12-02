import React, { useState, useEffect } from 'react';
import { useNavigate, Navigate, useSearchParams } from 'react-router-dom';
import { User, Lock, AlertCircle, Eye, EyeOff, Loader2, ShieldCheck, Zap, MapPin, Radio } from 'lucide-react';
import { useAuthStore } from '../store';
import clsx from 'clsx';
import { Brand, FlowArt, ThemeToggle } from '../components/ui';

export default function Login() {
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [showPassword, setShowPassword] = useState(false);
  const [isLoading, setIsLoading] = useState(false);
  const [error, setError] = useState('');
  const [otp, setOtp] = useState('');
  const [needOtp, setNeedOtp] = useState(false);

  const { login, isAuthenticated, user, sessionExpired, sessionExpiredMessage, clearSessionExpired } = useAuthStore();
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();

  // Check if user was redirected due to session expiration
  const sessionExpiredParam = searchParams.get('expired');

  useEffect(() => {
    // Clear session expired state when mounting login page
    if (sessionExpired) {
      clearSessionExpired();
    }

    // Prevent back button navigation after logout
    const handlePopState = () => {
      // Allow staying on login page
    };

    window.history.pushState(null, '', window.location.href);

    const handleBeforeUnload = () => {
      window.history.pushState(null, '', window.location.href);
    };

    window.addEventListener('popstate', handlePopState);
    window.addEventListener('beforeunload', handleBeforeUnload);

    return () => {
      window.removeEventListener('popstate', handlePopState);
      window.removeEventListener('beforeunload', handleBeforeUnload);
    };
  }, [sessionExpired, clearSessionExpired]);

  if (isAuthenticated) {
    return <Navigate to={user?.role === 'admin' ? '/admin' : '/user'} replace />;
  }

  const handleSubmit = async (e) => {
    e.preventDefault();
    setError('');

    if (!username.trim()) {
      setError('Username is required');
      return;
    }
    if (!password) {
      setError('Password is required');
      return;
    }
    if (username.length < 3) {
      setError('Username must be at least 3 characters');
      return;
    }

    setIsLoading(true);

    try {
      const loggedInUser = await login(username, password, otp);
      navigate(loggedInUser?.role === 'admin' ? '/admin' : '/user');
    } catch (err) {
      if (err.message === 'mfa_required') { setNeedOtp(true); setError('Enter an authenticator code or one-time recovery code'); }
      else setError(err.message || 'Invalid username or password');
    } finally {
      setIsLoading(false);
    }
  };

  const showSessionExpiredMessage = sessionExpiredParam === 'true' || sessionExpired;

  const features = [
    { icon: Zap, label: 'Fast authoritative DNS', desc: 'Hot-reloaded zones, no downtime' },
    { icon: ShieldCheck, label: 'DNSSEC built in', desc: 'Signing, DS records, key rollover' },
    { icon: MapPin, label: 'GeoDNS', desc: 'Country, region and city routing' },
    { icon: Radio, label: 'Replicated', desc: 'Signed config sync to every node' },
  ];

  return (
    <div className="min-h-screen flex bg-app" data-testid="login-page">
      {/* Brand panel */}
      <div className="hidden lg:flex lg:w-[48%] relative overflow-hidden bg-[#0a0a0a] text-white">
        <FlowArt className="absolute inset-0 w-full h-full text-white" />
        <div className="relative z-10 flex flex-col justify-between w-full p-12 xl:p-16">
          <Brand inverted />
          <div className="max-w-lg">
            <p className="text-[11px] font-medium uppercase tracking-[0.18em] text-white/45 mb-4">DNS control plane</p>
            <h1 className="font-display text-[36px] xl:text-[42px] font-semibold tracking-[-0.035em] leading-[1.08]">Authoritative DNS, under control.</h1>
            <p className="mt-5 text-base text-white/60 leading-relaxed">One place to run zones, servers, agents and GeoDNS — with the audit trail to prove it.</p>
            <ul className="mt-10 grid grid-cols-2 gap-x-8 gap-y-6">
              {features.map((f) => (
                <li key={f.label} className="flex gap-3">
                  <f.icon className="w-[18px] h-[18px] text-white/55 flex-shrink-0 mt-0.5" />
                  <div><p className="text-[13px] font-semibold text-white/90">{f.label}</p><p className="text-xs text-white/45 mt-1 leading-relaxed">{f.desc}</p></div>
                </li>
              ))}
            </ul>
          </div>
          <p className="text-xs text-white/35">&copy; {new Date().getFullYear()} OutisCloud</p>
        </div>
      </div>

      {/* Form */}
      <div className="w-full lg:w-[52%] flex flex-col">
        <div className="flex items-center justify-between p-4 lg:p-6">
          <div className="lg:hidden"><Brand /></div>
          <div className="flex-1" />
          <ThemeToggle />
        </div>
        <div className="flex-1 flex items-center justify-center px-5 pb-12">
          <div className="w-full max-w-[420px] animate-slide-in">
            <div className="bg-surface border border-line rounded-[24px] shadow-card p-6 sm:p-8">
              <p className="eyebrow mb-2">Sign in</p>
              <h2 className="font-display text-[30px] leading-tight font-semibold tracking-[-0.035em] text-ink">Welcome back</h2>
              <p className="text-sm text-muted mt-2 mb-7">Sign in to manage your DNS.</p>

              {showSessionExpiredMessage && (
                <div role="status" className="mb-5 p-3.5 rounded-[14px] border border-line bg-surface-2 flex items-start gap-3">
                  <AlertCircle className="w-[18px] h-[18px] text-muted mt-0.5 flex-shrink-0" />
                  <p className="text-sm text-ink">{sessionExpiredMessage || 'Your session has expired. Please log in again.'}</p>
                </div>
              )}
              {error && (
                <div role="alert" className="mb-5 p-3.5 rounded-[14px] border border-danger-500/30 bg-danger-500/[0.06] flex items-start gap-3">
                  <AlertCircle className="w-[18px] h-[18px] text-danger-500 mt-0.5 flex-shrink-0" />
                  <p className="text-sm text-ink">{error}</p>
                </div>
              )}

              <form onSubmit={handleSubmit} className="space-y-5" noValidate>
                <div>
                  <label htmlFor="username" className="form-label">Username</label>
                  <div className="relative">
                    <User className="absolute left-3.5 top-1/2 -translate-y-1/2 h-4 w-4 text-muted pointer-events-none" />
                    <input id="username" type="text" autoComplete="username" value={username} onChange={(e) => setUsername(e.target.value)}
                      className={clsx('input pl-10 py-3', error && !username && 'input-error')} placeholder="Enter your username" />
                  </div>
                </div>
                <div>
                  <label htmlFor="password" className="form-label">Password</label>
                  <div className="relative">
                    <Lock className="absolute left-3.5 top-1/2 -translate-y-1/2 h-4 w-4 text-muted pointer-events-none" />
                    <input id="password" type={showPassword ? 'text' : 'password'} autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)}
                      className={clsx('input pl-10 pr-11 py-3', error && !password && 'input-error')} placeholder="Enter your password" />
                    <button type="button" onClick={() => setShowPassword(!showPassword)} aria-label={showPassword ? 'Hide password' : 'Show password'}
                      className="absolute inset-y-0 right-0 px-3.5 flex items-center text-muted hover:text-ink">
                      {showPassword ? <EyeOff className="h-4 w-4" /> : <Eye className="h-4 w-4" />}
                    </button>
                  </div>
                </div>
                {needOtp && (
                  <div>
                    <label htmlFor="otp" className="form-label">Authentication or recovery code</label>
                    <input id="otp" inputMode="text" autoComplete="one-time-code" maxLength={64} value={otp}
                      onChange={(e) => setOtp(e.target.value.replace(/[^0-9a-f]/gi, ''))} className="input py-3 font-mono text-center" placeholder="123456" />
                  </div>
                )}
                <button type="submit" disabled={isLoading} className="btn-primary w-full py-3 text-sm">
                  {isLoading ? (<><Loader2 className="w-4 h-4 animate-spin" /><span>Signing in…</span></>) : 'Sign in'}
                </button>
              </form>
            </div>
            <p className="text-center text-[11px] text-muted mt-5">Protected control plane · OutisCloud DNS</p>
          </div>
        </div>
      </div>
    </div>
  );
}
