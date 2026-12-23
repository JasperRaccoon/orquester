import React, { useId, useState } from "react";
import { CircleAlert, Loader2 } from "lucide-react";
import { Button, Input, Mascot, Modal } from "../ui";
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

/** Why the sign-in failed, under the field it is about. */
const FormError: React.FC<{ id: string; children: React.ReactNode }> = ({ id, children }) => (
  <p id={id} role="alert" className="mt-2 flex items-start gap-1.5 text-xs text-danger animate-rise motion-reduce:animate-none">
    <CircleAlert size={13} className="mt-px shrink-0" aria-hidden />
    <span className="min-w-0 [overflow-wrap:anywhere]">{children}</span>
  </p>
);

const FIELD = "h-10 px-3 text-sm";
/** Full-width, stacked: one obvious way forward, one quiet way back. */
const STEP_BUTTON = "h-10 w-full text-sm";

const SignInForm: React.FC<{ connectionId: string }> = ({ connectionId }) => {
  const connections = useAppStore((s) => s.connections);
  const requiresUsername = useAppStore((s) => s.authRequiresUsername);
  const authError = useAppStore((s) => s.authError);
  const secondFactor = useAppStore((s) => s.authPrompt?.secondFactor);
  const submitCredentials = useAppStore((s) => s.submitCredentials);
  const connection = connections.find((c) => c.id === connectionId);
  const [stored] = useState(() => (connection ? loadStoredUsername(connection.endpoint) : undefined));
  const [username, setUsername] = useState(stored ?? "mapacho");
  // Someone who signed in here before is asked for one thing, the password;
  // the name is a line they can change.
  const [editingName, setEditingName] = useState(!stored);
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const errorId = useId();
  const showName = requiresUsername && editingName;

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
      className="max-w-[22rem]"
      ariaLabel="Sign in"
    >
      <div className="w-full overflow-y-auto px-6 pb-5 pt-7 short:pt-5">
        <div className="mb-5 flex flex-col items-center text-center short:mb-3">
          <div className="mb-3 short:hidden">
            <Mascot mood={authError ? "alert" : "idle"} size={68} watchful={!authError} />
          </div>
          <h2 className="text-title font-semibold text-neutral-50">
            {secondFactor ? "Enter your code" : "Sign in"}
          </h2>
          <p className="mt-0.5 w-full truncate text-ui text-neutral-400" title={connection?.name ?? "Server"}>
            {connection?.name ?? "Server"}
          </p>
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
            {showName ? (
              <Input
                autoFocus={!username || stored !== undefined}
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
                className={`${FIELD} mb-2`}
              />
            ) : requiresUsername ? (
              <>
                {/* Kept in the form, out of sight: a password manager pairs the password with it. */}
                <input
                  type="text"
                  name="username"
                  autoComplete="username"
                  value={username}
                  readOnly
                  tabIndex={-1}
                  aria-hidden
                  className="sr-only"
                />
                <p className="mb-2 flex items-center justify-between gap-2 text-ui text-neutral-300">
                  <span className="min-w-0 truncate" title={username}>
                    <span className="text-neutral-400">Signing in as</span> {username}
                  </span>
                  <button
                    type="button"
                    onClick={() => setEditingName(true)}
                    className="-mr-1.5 shrink-0 rounded px-1.5 py-0.5 text-xs text-neutral-400 transition-colors can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:min-h-10 coarse:-mr-3 coarse:px-3"
                  >
                    Change
                  </button>
                </p>
              </>
            ) : null}

            <Input
              autoFocus
              type="password"
              name="password"
              aria-label="Password"
              autoComplete="current-password"
              enterKeyHint="go"
              placeholder="Password"
              value={password}
              aria-invalid={authError ? true : undefined}
              aria-describedby={authError ? errorId : undefined}
              onChange={(e) => setPassword(e.target.value)}
              className={FIELD}
            />

            {authError && <FormError id={errorId}>{authError}</FormError>}

            <div className="mt-4 flex flex-col gap-1.5">
              <Button type="submit" className={STEP_BUTTON} disabled={!password || busy}>
                {busy && <Loader2 size={14} className="motion-safe:animate-spin" aria-hidden />}
                {busy ? "Signing in…" : "Sign in"}
              </Button>
              <Button
                type="button"
                variant="ghost"
                className={`${STEP_BUTTON} text-neutral-400`}
                onClick={() => useAppStore.setState({ authPrompt: null })}
              >
                Cancel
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
      <label htmlFor={inputId} className="sr-only">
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
        className="h-11 px-3 text-center font-mono text-title tracking-widest coarse:h-12 max-sm:text-title"
      />
      {authError && <FormError id={errorId}>{authError}</FormError>}
      <p id={hintId} className="mt-2 text-center text-xs text-balance text-neutral-400">
        From your authenticator app, or one of your recovery codes.
      </p>

      <div className="mt-4 flex flex-col gap-1.5">
        <Button type="submit" className={STEP_BUTTON} disabled={!code.trim() || busy}>
          {busy && <Loader2 size={14} className="motion-safe:animate-spin" aria-hidden />}
          {busy ? "Verifying…" : "Verify"}
        </Button>
        <Button
          type="button"
          variant="ghost"
          className={`${STEP_BUTTON} text-neutral-400`}
          disabled={busy}
          // Back to the password: the challenge goes with the code step.
          onClick={() => useAppStore.setState({ authPrompt: { connectionId }, authError: null })}
        >
          Back
        </Button>
      </div>
    </form>
  );
};
