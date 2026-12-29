import { useState } from "react";
import { Box, Link, Typography } from "@mui/material";
import { useEngine } from "../state/EngineProvider";

/** Emails `email` a link to set a new password. `server`: null for this site's. Give it `email` as its key: another address starts again. */
export function ForgotPassword({ server, email, disabled, onError }: { server: string | null; email: string; disabled: boolean; onError(e: unknown): void }) {
  const engine = useEngine();
  const [state, setState] = useState<"idle" | "sending" | "sent">("idle");
  const send = async () => {
    if (!engine) return;
    setState("sending");
    onError(null);
    try {
      await engine.call({ op: "resetRequest", server, email: email.trim() });
      setState("sent");
    } catch (e) {
      setState("idle");
      onError(e);
    }
  };
  return (
    <Box>
      {state === "sent" ? (
        <Typography variant="body2" role="status">
          If that address has an account, we sent it a link.
        </Typography>
      ) : (
        <Link component="button" type="button" variant="body2" disabled={disabled || state === "sending" || email.trim() === ""} onClick={() => void send()}>
          Forgot password?
        </Link>
      )}
    </Box>
  );
}
