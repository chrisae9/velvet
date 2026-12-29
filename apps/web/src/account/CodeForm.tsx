import { useCallback, useEffect, useState, type ReactNode } from "react";
import { Alert, Box, Button, TextField, Typography } from "@mui/material";
import type { SecondStepOptions } from "../core/generated/SecondStepOptions";
import { EngineError, type Second } from "../engine/rpc";
import { askPasskey, passkeysWork } from "../lib/passkey";
import { useEngine } from "../state/EngineProvider";

/** The password was right, and the account has two-step sign-in on. */
export const needsCode = (e: unknown): boolean => e instanceof EngineError && e.code === "second_step_required";

type Props = {
  /** Whose sign-in; `server`: null for this site's. */
  server: string | null;
  email: string;
  password: string;
  busy: boolean;
  status?: ReactNode;
  /** The last try's, shown until the next. */
  error: ReactNode;
  onSubmit(second: Second): void;
  onBack(): void;
};

function helpText(options: SecondStepOptions | null, passkey: boolean): string {
  if (options === null || options.app) return passkey ? "Or enter the code from your authenticator app, or a recovery code." : "Enter the code from your authenticator app, or a recovery code.";
  return passkey ? "Or enter a recovery code." : "Your passkey doesn't work here. Enter a recovery code.";
}

/** The second step of a sign-in: a passkey, a code from the authenticator app, or a recovery code. */
export function CodeForm({ server, email, password, busy, status, error, onSubmit, onBack }: Props) {
  const engine = useEngine();
  const [code, setCode] = useState("");
  // Undefined until the server said; null if it couldn't (a server from before passkeys): a code it is.
  const [options, setOptions] = useState<SecondStepOptions | null | undefined>(undefined);
  const [fresh, setFresh] = useState(false);
  const [asking, setAsking] = useState(false);
  const [refused, setRefused] = useState<string | null>(null);

  const read = useCallback(async () => {
    if (!engine) return null;
    return engine.call<SecondStepOptions>({ op: "secondStepOptions", server, email, password }).catch(() => null);
  }, [engine, server, email, password]);
  // At first, and again after a try that failed: its challenge is used up.
  useEffect(() => {
    if (busy) return;
    let stale = false;
    void read().then((o) => {
      if (stale) return;
      setOptions(o);
      setFresh(true);
    });
    return () => {
      stale = true;
    };
  }, [busy, read]);

  const request = passkeysWork(options?.passkey?.rp_id) ? options?.passkey : null;
  // At once, from the click: Safari shows its sheet only then.
  const ask = async () => {
    if (!request) return;
    setAsking(true);
    setRefused(null);
    try {
      const passkey = await askPasskey(request);
      setFresh(false);
      onSubmit({ passkey });
    } catch (e) {
      setRefused((e as Error).message);
    }
    setAsking(false);
  };
  const waiting = busy || asking;

  return (
    <Box
      component="form"
      noValidate
      onSubmit={(e) => {
        e.preventDefault();
        setRefused(null);
        onSubmit({ code });
      }}
      sx={{ display: "flex", flexDirection: "column", gap: 1.5 }}
    >
      <Typography component="h2" variant="subtitle1">
        Two-step sign-in
      </Typography>
      {request && (
        <Button variant="contained" onClick={() => void ask()} disabled={waiting || !fresh}>
          Use your passkey
        </Button>
      )}
      <Typography color="text.secondary" id="second-step-help">
        {options === undefined ? "\u00a0" : helpText(options, !!request)}
      </Typography>
      <TextField
        label="Code"
        autoComplete="one-time-code"
        value={code}
        onChange={(e) => setCode(e.target.value)}
        fullWidth
        size="small"
        autoFocus
        disabled={waiting}
        spellCheck={false}
        slotProps={{ htmlInput: { "aria-describedby": "second-step-help", autoCapitalize: "none" } }}
      />
      {status}
      {refused === null ? error : <Alert severity="error">{refused}</Alert>}
      <Box sx={{ display: "flex", gap: 1, justifyContent: "flex-end", flexWrap: "wrap" }}>
        <Button onClick={onBack}>Back</Button>
        <Button type="submit" variant={request ? "outlined" : "contained"} disabled={waiting || code.trim() === ""}>
          Sign in
        </Button>
      </Box>
    </Box>
  );
}
