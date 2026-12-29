import { useCallback, useEffect, useState } from "react";
import { Alert, Box, Button, Dialog, DialogActions, DialogContent, DialogContentText, DialogTitle, TextField, Typography } from "@mui/material";
import QRCode from "qrcode";
import type { AppSetup } from "../core/generated/AppSetup";
import type { SecondStep } from "../core/generated/SecondStep";
import { EngineError } from "../engine/rpc";
import { useEngine } from "../state/EngineProvider";
import { CopyButton } from "./CopyButton";
import { PasswordPrompt, passwordErrorText } from "./PasswordPrompt";

/** "3 recovery codes left." */
export function codesLeftText(n: number): string {
  if (n === 0) return "No recovery codes left.";
  return n === 1 ? "1 recovery code left." : `${n} recovery codes left.`;
}

type Asking = "app" | "codes" | "off" | null;

/** Two-step sign-in: turn it on with an authenticator app, move it to another app, new recovery codes, turn it off. */
export function SecondStepPanel() {
  const engine = useEngine();
  const [state, setState] = useState<SecondStep | "none" | null>(null);
  const [asking, setAsking] = useState<Asking>(null);
  const [setup, setSetup] = useState<AppSetup | null>(null);
  const [codes, setCodes] = useState<string[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  const read = useCallback(() => {
    if (!engine) return;
    engine.call<SecondStep>({ op: "secondStep" }).then(
      (s) => {
        setState(s);
        setError(null);
      },
      (e: unknown) => {
        // A server from before two-step sign-in.
        if (e instanceof EngineError && (e.code === "not_found" || e.code === "http_404")) setState("none");
        else setError(passwordErrorText(e));
      },
    );
  }, [engine]);
  useEffect(read, [read]);

  if (state === "none") return <Typography color="text.secondary">This server doesn&apos;t have two-step sign-in.</Typography>;
  const on = state?.app === true;

  const submit = async (password: string) => {
    if (!engine) return;
    if (asking === "app") setSetup(await engine.call<AppSetup>({ op: "secondStepApp", password }));
    else if (asking === "codes") setCodes(await engine.call<string[]>({ op: "secondStepRecoveryCodes", password }));
    else await engine.call({ op: "secondStepOff", password });
    setAsking(null);
    read();
  };
  const prompt = {
    app: on
      ? { title: "Change authenticator app", message: "Your current app works until the new one is set up.", confirmLabel: "Continue" }
      : { title: "Turn on two-step sign-in", message: "You'll need an authenticator app, such as 1Password or Google Authenticator.", confirmLabel: "Continue" },
    codes: { title: "New recovery codes", message: "Your old recovery codes will stop working.", confirmLabel: "Get new codes" },
    off: { title: "Turn off two-step sign-in?", message: "Signing in will only need your password.", confirmLabel: "Turn off" },
  };

  return (
    <>
      <Typography color="text.secondary">
        {on ? `On. ${codesLeftText(state.recovery_codes)}` : "Ask for a code from an authenticator app when you sign in."}
      </Typography>
      {error && <Alert severity="error">{error}</Alert>}
      <Box sx={{ display: "flex", gap: 1, flexWrap: "wrap" }}>
        {on ? (
          <>
            <Button variant="outlined" onClick={() => setAsking("codes")}>
              New recovery codes
            </Button>
            <Button variant="outlined" onClick={() => setAsking("app")}>
              Change app
            </Button>
            <Button color="error" onClick={() => setAsking("off")}>
              Turn off
            </Button>
          </>
        ) : (
          <Button variant="outlined" disabled={state === null} onClick={() => setAsking("app")}>
            Turn on
          </Button>
        )}
      </Box>
      {asking !== null && <PasswordPrompt open {...prompt[asking]} destructive={asking === "off"} onSubmit={submit} onClose={() => setAsking(null)} />}
      {setup !== null && (
        <SetupDialog
          setup={setup}
          onClose={() => setSetup(null)}
          onConfirmed={(made) => {
            setSetup(null);
            setCodes(made);
            read();
          }}
        />
      )}
      {codes !== null && <CodesDialog codes={codes} onClose={() => setCodes(null)} />}
    </>
  );
}

function SetupDialog({ setup, onConfirmed, onClose }: { setup: AppSetup; onConfirmed(codes: string[] | null): void; onClose(): void }) {
  const engine = useEngine();
  const [qr, setQr] = useState<string | null>(null);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let stale = false;
    QRCode.toDataURL(setup.uri, { margin: 2, width: 200, errorCorrectionLevel: "M" }).then(
      (url) => {
        if (!stale) setQr(url);
      },
      // The key is there to type. Nothing is logged: the address holds it.
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [setup.uri]);

  const submit = async () => {
    if (!engine) return;
    setBusy(true);
    setError(null);
    try {
      onConfirmed(await engine.call<string[] | null>({ op: "secondStepConfirm", code }));
    } catch (e) {
      setError(passwordErrorText(e));
      setBusy(false);
    }
  };

  return (
    <Dialog open onClose={busy ? undefined : onClose} maxWidth="xs" fullWidth aria-labelledby="second-step-setup-title">
      <DialogTitle id="second-step-setup-title">Set up your authenticator app</DialogTitle>
      <Box
        component="form"
        noValidate
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <DialogContent sx={{ display: "flex", flexDirection: "column", gap: 2 }}>
          <DialogContentText>Scan this with your app, or enter the key. Then enter the code it shows.</DialogContentText>
          {qr !== null && <Box component="img" src={qr} alt="QR code for your authenticator app" sx={{ width: 200, height: 200, alignSelf: "center", bgcolor: "#fff" }} />}
          <Box sx={{ display: "flex", gap: 1, alignItems: "flex-start" }}>
            <TextField
              label="Key"
              value={setup.secret}
              fullWidth
              size="small"
              slotProps={{ htmlInput: { readOnly: true, spellCheck: false }, input: { sx: { fontFamily: "monospace", fontSize: 12 } } }}
              onFocus={(e) => e.target.select()}
            />
            <CopyButton text={setup.secret} />
          </Box>
          <TextField
            label="Code"
            autoComplete="one-time-code"
            value={code}
            onChange={(e) => setCode(e.target.value)}
            fullWidth
            size="small"
            autoFocus
            disabled={busy}
            slotProps={{ htmlInput: { inputMode: "numeric" } }}
          />
          {error && <Alert severity="error">{error}</Alert>}
        </DialogContent>
        <DialogActions>
          <Button onClick={onClose} disabled={busy}>
            Cancel
          </Button>
          <Button type="submit" variant="contained" disabled={busy || code.trim() === ""}>
            Confirm
          </Button>
        </DialogActions>
      </Box>
    </Dialog>
  );
}

/** Shown once: only a button closes it. */
function CodesDialog({ codes, onClose }: { codes: string[]; onClose(): void }) {
  return (
    <Dialog open maxWidth="xs" fullWidth aria-labelledby="recovery-codes-title">
      <DialogTitle id="recovery-codes-title">Save your recovery codes</DialogTitle>
      <DialogContent sx={{ display: "flex", flexDirection: "column", gap: 2 }}>
        <DialogContentText>Use one to sign in if you lose your authenticator app. Each works once. They won&apos;t be shown again.</DialogContentText>
        <Box component="ul" aria-label="Recovery codes" sx={{ m: 0, p: 0, listStyle: "none", display: "grid", gridTemplateColumns: "1fr 1fr", gap: 1, fontFamily: "monospace" }}>
          {codes.map((c) => (
            <li key={c}>{c}</li>
          ))}
        </Box>
        <Box>
          <CopyButton text={codes.join("\n")} />
        </Box>
      </DialogContent>
      <DialogActions>
        <Button variant="contained" onClick={onClose}>
          I saved them
        </Button>
      </DialogActions>
    </Dialog>
  );
}
