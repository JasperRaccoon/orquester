import React, { useId, useState } from "react";
import { Loader2, Lock } from "lucide-react";
import { Button, Input, Modal } from "../ui";
import { useAppStore } from "../../store/app";
import { loadStoredUsername } from "../../lib/auth";

/**
 * Sign-in prompt for a password-protected daemon. The password is sent to the
 * daemon's login route once; the daemon answers with a revocable session token,
 * which is all the client stores (with the username, to pre-fill this form).
 * With the daemon's second factor on it answers a challenge instead, and the
 * prompt asks for an authentication code to finish.
 */
export const AuthModal: React.FC = () => {
  const connectionId = useAppStore((s) => s.authPrompt?.connectionId);
  // Keyed by connection: each prompt starts from that endpoint's stored username.
  return connectionId ? <SignInForm key={connectionId} connectionId={connectionId} /> : null;
};

const SignInForm: React.FC<{ connectionId: string }> = ({ connectionId }) => {
  const connections = useAppStore((s) => s.connections);
  const requiresUsername = useAppStore((s) => s.authRequiresUsername);
  const authError = useAppStore((s) => s.authError);
  const secondFactor = useAppStore((s) => s.authPrompt?.secondFactor);
  const submitCredentials = useAppStore((s) => s.submitCredentials);
  const connection = connections.find((c) => c.id === connectionId);
  const [username, setUsername] = useState(() => (connection ? loadStoredUsername(connection.endpoint) : undefined) ?? "mapacho");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async () => {
    if (!password || busy) {
      return;
    }
    setBusy(true);
    await submitCredentials(username, password);
    setBusy(false);
    setPassword("");
  };

  return (
    <Modal
      open
      onClose={() => useAppStore.setState({ authPrompt: null })}
      className="max-w-sm"
      ariaLabel="Authentication required"
    >
      <div className="w-full overflow-y-auto p-5">
        <div className="mb-4 flex items-center gap-2.5">
          <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md bg-neutral-800 text-neutral-300">
            <Lock size={16} aria-hidden />
          </span>
          <div className="min-w-0">
            <p className="text-sm font-medium text-neutral-100">Authentication required</p>
            <p className="truncate text-xs text-neutral-500" title={connection?.name ?? "Server"}>
              {connection?.name ?? "Server"}
            </p>
          </div>
        </div>

        {secondFactor ? (
          // Keyed by challenge: a new one (after a timeout) starts with an empty field.
          <CodeStep key={secondFactor.challenge} connectionId={connectionId} authError={authError} />
        ) : (
          // A real form: Enter submits from either field, and password
          // managers recognise the pair and offer to fill it.
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void submit();
            }}
          >
            {requiresUsername ? (
              <Input
                autoFocus
                name="username"
                aria-label="Username"
                autoComplete="username"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                enterKeyHint="next"
                placeholder="Username"
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                className="mb-2"
              />
            ) : null}

            <Input
              autoFocus={!requiresUsername}
              type="password"
              name="password"
              aria-label="Password"
              autoComplete="current-password"
              enterKeyHint="go"
              placeholder="Password"
              value={password}
              aria-invalid={authError ? true : undefined}
              onChange={(e) => setPassword(e.target.value)}
            />

            {authError && (
              <p role="alert" className="mt-2 text-xs text-danger">
                {authError}
              </p>
            )}

            <div className="mt-4 flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="w-full sm:w-auto"
                onClick={() => useAppStore.setState({ authPrompt: null })}
              >
                Cancel
              </Button>
              <Button type="submit" size="sm" className="w-full sm:w-auto" disabled={!password || busy}>
                {busy && <Loader2 size={13} className="motion-safe:animate-spin" aria-hidden />}
                {busy ? "Signing in…" : "Sign in"}
              </Button>
            </div>
          </form>
        )}
      </div>
    </Modal>
  );
};

/** The second step of a challenged sign-in: an authenticator code or a recovery code. */
const CodeStep: React.FC<{ connectionId: string; authError: string | null }> = ({ connectionId, authError }) => {
  const submitSecondFactor = useAppStore((s) => s.submitSecondFactor);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const inputId = useId();
  const hintId = useId();
  const errorId = useId();

  const submit = async () => {
    if (!code.trim() || busy) {
      return;
    }
    setBusy(true);
    await submitSecondFactor(code);
    setBusy(false);
    setCode("");
  };

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <label htmlFor={inputId} className="mb-1 block text-xs text-neutral-400">
        Authentication code
      </label>
      {/* No numeric keypad or length cap: a recovery code (xxxxx-xxxxx) is accepted too. */}
      <Input
        id={inputId}
        autoFocus
        autoComplete="one-time-code"
        autoCapitalize="none"
        autoCorrect="off"
        spellCheck={false}
        enterKeyHint="go"
        value={code}
        aria-describedby={authError ? `${hintId} ${errorId}` : hintId}
        aria-invalid={authError ? true : undefined}
        onChange={(e) => setCode(e.target.value)}
      />
      <p id={hintId} className="mt-1.5 text-xs text-neutral-500">
        Open your authenticator app, or enter one of your recovery codes.
      </p>

      {authError && (
        <p id={errorId} role="alert" className="mt-2 text-xs text-danger">
          {authError}
        </p>
      )}

      <div className="mt-4 flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="w-full sm:w-auto"
          disabled={busy}
          // Back to the password: the challenge goes with the code step.
          onClick={() => useAppStore.setState({ authPrompt: { connectionId }, authError: null })}
        >
          Back
        </Button>
        <Button type="submit" size="sm" className="w-full sm:w-auto" disabled={!code.trim() || busy}>
          {busy && <Loader2 size={13} className="motion-safe:animate-spin" aria-hidden />}
          {busy ? "Verifying…" : "Verify"}
        </Button>
      </div>
    </form>
  );
};
