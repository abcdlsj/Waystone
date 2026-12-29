import React, { useEffect, useState } from "react";
import { X } from "lucide-react";
import type { AccountStatus, PendingDeviceFlow } from "../types";

interface AccountModalProps {
  open: boolean;
  isTauri: boolean;
  status: AccountStatus;
  onClose: () => void;
  onConnectServer: (serverUrl: string) => Promise<void>;
  onDisconnectServer: () => Promise<void>;
  onDeepLink: (rawUrl: string) => Promise<void>;
  onBrowserSignIn: () => Promise<string>;
  onDeviceStart: () => Promise<PendingDeviceFlow>;
  onDeviceCancel: () => Promise<void>;
  onRecoveryLogin: (handle: string, recoveryKey: string) => Promise<void>;
  onUnlockVault: (recoveryKey: string) => Promise<void>;
  onRefresh: () => Promise<void>;
  onSync: () => Promise<void>;
  onSignOut: () => Promise<void>;
  onSetPaused: (paused: boolean) => Promise<void>;
  onSetIncludeSecrets: (include: boolean) => Promise<void>;
  onRevokeSession: (sessionId: string) => Promise<void>;
}

type SignInMode = "browser" | "device" | "recovery";

export function AccountModal({
  open,
  isTauri,
  status,
  onClose,
  onConnectServer,
  onDisconnectServer,
  onDeepLink,
  onBrowserSignIn,
  onDeviceStart,
  onDeviceCancel,
  onRecoveryLogin,
  onUnlockVault,
  onRefresh,
  onSync,
  onSignOut,
  onSetPaused,
  onSetIncludeSecrets,
  onRevokeSession,
}: AccountModalProps) {
  const [serverInput, setServerInput] = useState(status.serverUrl);
  const [signInMode, setSignInMode] = useState<SignInMode>("browser");
  const [authUrl, setAuthUrl] = useState<string | null>(null);
  const [recoveryHandle, setRecoveryHandle] = useState("");
  const [recoveryKey, setRecoveryKey] = useState("");
  const [unlockKey, setUnlockKey] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [localError, setLocalError] = useState<string | null>(null);

  useEffect(() => {
    if (open) {
      setServerInput(status.serverUrl || "");
      setLocalError(null);
      setAuthUrl(null);
    }
  }, [open, status.serverUrl]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  if (!open) return null;

  async function runAction(label: string, fn: () => Promise<void>) {
    setBusy(label);
    setLocalError(null);
    try {
      await fn();
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  async function handleConnectSubmit(e: React.FormEvent) {
    e.preventDefault();
    const raw = serverInput.trim();
    if (!raw) return;
    await runAction("connect", async () => {
      if (raw.toLowerCase().startsWith("waystone://")) {
        await onDeepLink(raw);
      } else {
        await onConnectServer(raw);
      }
    });
  }

  async function handleBrowserLogin() {
    await runAction("browser", async () => {
      const url = await onBrowserSignIn();
      setAuthUrl(url);
    });
  }

  async function handleDeviceLogin() {
    await runAction("device", async () => {
      await onDeviceStart();
    });
  }

  async function handleRecoverySubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!recoveryHandle.trim() || !recoveryKey.trim()) return;
    await runAction("recovery", async () => {
      await onRecoveryLogin(recoveryHandle.trim(), recoveryKey.trim());
      setRecoveryKey("");
    });
  }

  async function handleUnlockSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (!unlockKey.trim()) return;
    await runAction("unlock", async () => {
      await onUnlockVault(unlockKey.trim());
      setUnlockKey("");
    });
  }

  const syncSummary = !status.configured
    ? "LOCAL ONLY"
    : !status.signedIn
      ? "SIGNED OUT"
      : !status.vaultUnlocked
        ? "VAULT LOCKED"
        : status.syncPaused
          ? "SYNC PAUSED"
          : status.syncing
            ? "SYNCING"
            : `REV ${status.revision}`;

  const errorText = localError || status.lastError || null;

  return (
    <div
      className="account-backdrop"
      role="presentation"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="account-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="account-modal-title"
      >
        <header className="account-modal-header">
          <div>
            <div className="account-kicker mono">
              ACCOUNT · {syncSummary}
            </div>
            <h2 id="account-modal-title">
              {status.configured
                ? status.signedIn
                  ? status.user?.displayName || status.user?.handle || "Signed In"
                  : "Connect Account"
                : "Account & Sync"}
            </h2>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="Close account modal"
            onClick={onClose}
          >
            <X size={14} />
          </button>
        </header>

        {!isTauri && (
          <div className="account-notice mono">
            Preview mode: account sync commands require the Waystone desktop runtime.
          </div>
        )}

        {errorText && <div className="banner-error mono">{errorText}</div>}

        <div className="account-modal-body">
          {!status.configured ? (
            <form className="account-section" onSubmit={handleConnectSubmit}>
              <p className="account-desc">
                Waystone stays strictly local by default. Connect an optional ID server
                to encrypt and sync pairing endpoints, trusted host keys, port-forward
                rules, and stream presets across your devices.
              </p>
              <label className="pair-field">
                <span className="mono">SERVER URL OR CONNECT LINK</span>
                <input
                  type="text"
                  className="input-field mono"
                  value={serverInput}
                  onChange={(e) => setServerInput(e.target.value)}
                  placeholder="https://id.example.com or waystone://account/connect?server=..."
                  spellCheck={false}
                  autoCapitalize="off"
                />
              </label>
              <div className="account-row-actions">
                <button
                  type="submit"
                  className="btn-primary"
                  disabled={!isTauri || busy !== null || !serverInput.trim()}
                >
                  {busy === "connect" ? "Connecting..." : "Connect Server"}
                </button>
              </div>
            </form>
          ) : !status.signedIn ? (
            <>
              <div className="account-server-bar">
                <div className="account-server-meta">
                  <span className="spec-kicker mono">SERVER</span>
                  <span className="mono account-server-url">{status.serverUrl}</span>
                </div>
                <button
                  type="button"
                  className="btn-secondary"
                  disabled={!isTauri || busy !== null}
                  onClick={() => runAction("disconnect", onDisconnectServer)}
                >
                  Disconnect Server
                </button>
              </div>

              <div className="account-tabs mono">
                {(
                  [
                    { id: "browser", label: "BROWSER" },
                    { id: "device", label: "DEVICE CODE / QR" },
                    { id: "recovery", label: "RECOVERY KEY" },
                  ] as const
                ).map((t) => (
                  <button
                    key={t.id}
                    type="button"
                    className={signInMode === t.id ? "is-active" : ""}
                    onClick={() => setSignInMode(t.id)}
                  >
                    {t.label}
                  </button>
                ))}
              </div>

              {signInMode === "browser" && (
                <div className="account-section">
                  <p className="account-desc">
                    Opens your system browser with PKCE and returns automatically via
                    the local callback or <code>waystone://</code> URL scheme.
                  </p>
                  <div className="account-row-actions">
                    <button
                      type="button"
                      className="btn-primary"
                      disabled={!isTauri || busy !== null}
                      onClick={handleBrowserLogin}
                    >
                      {busy === "browser" ? "Opening Browser..." : "Sign In with Browser"}
                    </button>
                  </div>
                  {authUrl && (
                    <div className="account-hint mono">
                      If your browser did not open, visit: <code>{authUrl}</code>
                    </div>
                  )}
                </div>
              )}

              {signInMode === "device" && (
                <div className="account-section">
                  {status.pendingDevice ? (
                    <div className="account-device-box">
                      {status.pendingDevice.qrSvg && (
                        <div className="account-qr-wrap">
                          <img
                            className="account-qr"
                            src={`data:image/svg+xml;utf8,${encodeURIComponent(status.pendingDevice.qrSvg)}`}
                            alt="Device verification QR code"
                          />
                        </div>
                      )}
                      <div className="account-device-details">
                        <span className="spec-kicker mono">USER CODE</span>
                        <div className="account-user-code mono">
                          {status.pendingDevice.userCode}
                        </div>
                        <span className="spec-kicker mono">VERIFICATION URI</span>
                        <div className="mono account-uri">
                          {status.pendingDevice.verificationUriComplete ||
                            status.pendingDevice.verificationUri}
                        </div>
                        <div className="account-row-actions">
                          <button
                            type="button"
                            className="btn-secondary"
                            disabled={busy !== null}
                            onClick={() => runAction("device-cancel", onDeviceCancel)}
                          >
                            Cancel Device Sign-In
                          </button>
                        </div>
                      </div>
                    </div>
                  ) : (
                    <>
                      <p className="account-desc">
                        Generate a one-time 8-character code and QR code to authorize
                        this desktop controller from another signed-in device.
                      </p>
                      <div className="account-row-actions">
                        <button
                          type="button"
                          className="btn-primary"
                          disabled={!isTauri || busy !== null}
                          onClick={handleDeviceLogin}
                        >
                          {busy === "device" ? "Starting..." : "Generate Device Code"}
                        </button>
                      </div>
                    </>
                  )}
                </div>
              )}

              {signInMode === "recovery" && (
                <form className="account-section" onSubmit={handleRecoverySubmit}>
                  <p className="account-desc">
                    Sign in and unlock your encrypted sync vault in one step using your
                    account handle and Recovery Key.
                  </p>
                  <label className="pair-field">
                    <span className="mono">HANDLE OR EMAIL</span>
                    <input
                      type="text"
                      className="input-field"
                      value={recoveryHandle}
                      onChange={(e) => setRecoveryHandle(e.target.value)}
                      placeholder="alice"
                      autoCapitalize="off"
                      spellCheck={false}
                    />
                  </label>
                  <label className="pair-field">
                    <span className="mono">RECOVERY KEY</span>
                    <input
                      type="password"
                      className="input-field mono"
                      value={recoveryKey}
                      onChange={(e) => setRecoveryKey(e.target.value)}
                      placeholder="XXXX-XXXX-XXXX-..."
                      autoCapitalize="off"
                      spellCheck={false}
                    />
                  </label>
                  <div className="account-row-actions">
                    <button
                      type="submit"
                      className="btn-primary"
                      disabled={
                        !isTauri ||
                        busy !== null ||
                        !recoveryHandle.trim() ||
                        !recoveryKey.trim()
                      }
                    >
                      {busy === "recovery" ? "Signing In..." : "Sign In & Unlock"}
                    </button>
                  </div>
                </form>
              )}
            </>
          ) : (
            <>
              <div className="account-server-bar">
                <div className="account-server-meta">
                  <span className="spec-kicker mono">
                    {status.user?.handle ? `@${status.user.handle}` : "USER"} ·{" "}
                    {status.serverUrl}
                  </span>
                  <span className="mono account-sync-meta">
                    Namespace {status.namespace} · Revision {status.revision}
                    {status.lastSyncAt ? ` · Last sync ${status.lastSyncAt}` : ""}
                    {status.pendingSync ? " · Pending upload" : ""}
                  </span>
                </div>
                <div className="account-row-actions">
                  <button
                    type="button"
                    className="btn-secondary"
                    disabled={!isTauri || busy !== null}
                    onClick={() => runAction("refresh", onRefresh)}
                  >
                    Refresh
                  </button>
                  <button
                    type="button"
                    className="btn-primary"
                    disabled={!isTauri || busy !== null || !status.vaultUnlocked}
                    onClick={() => runAction("sync", onSync)}
                  >
                    {busy === "sync" || status.syncing ? "Syncing..." : "Sync Now"}
                  </button>
                </div>
              </div>

              {!status.vaultUnlocked && (
                <form className="account-section account-vault-box" onSubmit={handleUnlockSubmit}>
                  <div className="spec-kicker mono">VAULT LOCKED</div>
                  <p className="account-desc">
                    Enter your Recovery Key to unwrap the Master Vault Key and decrypt
                    synced pairing config, trusted devices, and stream presets.
                  </p>
                  <div className="account-inline-form">
                    <input
                      type="password"
                      className="input-field mono"
                      value={unlockKey}
                      onChange={(e) => setUnlockKey(e.target.value)}
                      placeholder="Recovery Key"
                      autoCapitalize="off"
                      spellCheck={false}
                    />
                    <button
                      type="submit"
                      className="btn-primary"
                      disabled={!isTauri || busy !== null || !unlockKey.trim()}
                    >
                      {busy === "unlock" ? "Unlocking..." : "Unlock Vault"}
                    </button>
                  </div>
                </form>
              )}

              <div className="account-section">
                <div className="account-toggles">
                  <div className="account-toggle-row">
                    <div>
                      <div className="account-toggle-title">Pause background sync</div>
                      <div className="account-toggle-sub">
                        Keep account session active without pushing or pulling changes.
                      </div>
                    </div>
                    <button
                      type="button"
                      className="btn-secondary mono"
                      disabled={!isTauri || busy !== null}
                      onClick={() =>
                        runAction("pause", () => onSetPaused(!status.syncPaused))
                      }
                    >
                      {status.syncPaused ? "PAUSED" : "ACTIVE"}
                    </button>
                  </div>

                  <div className="account-toggle-row">
                    <div>
                      <div className="account-toggle-title">Sync pairing fingerprint</div>
                      <div className="account-toggle-sub">
                        Local Ed25519 device signing keys always remain local-only.
                      </div>
                    </div>
                    <button
                      type="button"
                      className="btn-secondary mono"
                      disabled={!isTauri || busy !== null}
                      onClick={() =>
                        runAction("secrets", () =>
                          onSetIncludeSecrets(!status.includeSecrets),
                        )
                      }
                    >
                      {status.includeSecrets ? "ENABLED" : "DISABLED"}
                    </button>
                  </div>
                </div>
              </div>

              <div className="account-section">
                <div className="account-section-header">
                  <span className="spec-kicker mono">
                    ACTIVE SESSIONS ({status.sessions.length})
                  </span>
                </div>
                {status.sessions.length === 0 ? (
                  <div className="account-empty mono">
                    No active session list loaded yet. Click Refresh to fetch sessions.
                  </div>
                ) : (
                  <div className="account-session-list">
                    {status.sessions.map((sess) => (
                      <div key={sess.id} className="account-session-row">
                        <div className="account-session-info">
                          <div className="account-session-name">
                            {sess.deviceName || sess.deviceId || "Unnamed Device"}
                            {sess.current && (
                              <span className="account-tag mono">[CURRENT]</span>
                            )}
                          </div>
                          <div className="account-session-meta mono">
                            {[sess.appId, sess.platform, sess.appVersion]
                              .filter(Boolean)
                              .join(" · ")}
                            {sess.lastSeenAt ? ` · Last seen ${sess.lastSeenAt}` : ""}
                          </div>
                        </div>
                        <button
                          type="button"
                          className="btn-danger"
                          disabled={!isTauri || busy !== null}
                          onClick={() =>
                            runAction(`revoke-${sess.id}`, () =>
                              onRevokeSession(sess.id),
                            )
                          }
                        >
                          Revoke
                        </button>
                      </div>
                    ))}
                  </div>
                )}
              </div>

              <div className="account-footer-actions">
                <button
                  type="button"
                  className="btn-secondary"
                  disabled={!isTauri || busy !== null}
                  onClick={() => runAction("signout", onSignOut)}
                >
                  Sign Out
                </button>
                <button
                  type="button"
                  className="btn-danger"
                  disabled={!isTauri || busy !== null}
                  onClick={() => runAction("disconnect", onDisconnectServer)}
                >
                  Disconnect Server
                </button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
