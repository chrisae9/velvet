import { useState, type ReactNode } from "react";
import { Box, Button, TextField, Typography } from "@mui/material";
import { EngineError } from "../engine/rpc";

/** The password was right, and the account has two-step sign-in on. */
export const needsCode = (e: unknown): boolean => e instanceof EngineError && e.code === "second_step_required";

/** The second step of a sign-in: a code from the authenticator app, or a recovery code. */
export function CodeForm({ busy, status, error, onSubmit, onBack }: { busy: boolean; status?: ReactNode; error: ReactNode; onSubmit(code: string): void; onBack(): void }) {
  const [code, setCode] = useState("");
  return (
    <Box
      component="form"
      noValidate
      onSubmit={(e) => {
        e.preventDefault();
        onSubmit(code);
      }}
      sx={{ display: "flex", flexDirection: "column", gap: 1.5 }}
    >
      <Typography component="h2" variant="subtitle1">
        Two-step sign-in
      </Typography>
      <Typography color="text.secondary" id="second-step-help">
        Enter the code from your authenticator app, or a recovery code.
      </Typography>
      <TextField
        label="Code"
        autoComplete="one-time-code"
        value={code}
        onChange={(e) => setCode(e.target.value)}
        fullWidth
        size="small"
        autoFocus
        disabled={busy}
        spellCheck={false}
        slotProps={{ htmlInput: { "aria-describedby": "second-step-help", autoCapitalize: "none" } }}
      />
      {status}
      {error}
      <Box sx={{ display: "flex", gap: 1, justifyContent: "flex-end", flexWrap: "wrap" }}>
        <Button onClick={onBack}>Back</Button>
        <Button type="submit" variant="contained" disabled={busy || code.trim() === ""}>
          Sign in
        </Button>
      </Box>
    </Box>
  );
}
