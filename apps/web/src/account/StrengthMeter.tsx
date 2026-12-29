import { useEffect, useState } from "react";
import { Box, TextField, Typography } from "@mui/material";
import type { Strength } from "../engine/rpc";
import { useEngine } from "../state/EngineProvider";

/** The shortest password the forms accept (the server's minimum), in characters. */
export const MIN_PASSWORD = 8;

/** Whether `password` is long enough to submit. */
export const longEnough = (password: string): boolean => [...password].length >= MIN_PASSWORD;

/** A new password, once more. The form can go on when the two are the same. */
export function RepeatPassword({ password, value, onChange, disabled }: { password: string; value: string; onChange(value: string): void; disabled: boolean }) {
  // Said while typing only once it can't become the same any more.
  const wrong = !password.startsWith(value);
  const [left, setLeft] = useState(false);
  const differs = value !== "" && (wrong || (left && value !== password));
  return (
    <TextField
      label="Repeat password"
      type="password"
      autoComplete="new-password"
      value={value}
      onChange={(e) => onChange(e.target.value)}
      onFocus={() => setLeft(false)}
      onBlur={() => setLeft(true)}
      error={differs}
      helperText={differs && "The passwords don't match."}
      fullWidth
      size="small"
      disabled={disabled}
    />
  );
}

const LEVELS = [
  { label: "Weak", color: "error.main" },
  { label: "Weak", color: "error.main" },
  { label: "Fair", color: "warning.main" },
  { label: "Good", color: "success.light" },
  { label: "Strong", color: "success.main" },
] as const;

const DEBOUNCE_MS = 150;

/**
 * How guessable `password` is: a 4-segment bar and a label, the warning and suggestions under it. Advice only: it
 * never blocks a submit, except that under {@link MIN_PASSWORD} characters it says so (the form disables submit).
 */
export function StrengthMeter({ password, email }: { password: string; email: string }) {
  const engine = useEngine();
  // The answer and the password it is for: an answer for a password that has since changed is never shown.
  const [answer, setAnswer] = useState<{ password: string; email: string; strength: Strength } | null>(null);
  const long = longEnough(password);

  useEffect(() => {
    if (!engine || !long) return;
    let stale = false;
    const timer = setTimeout(() => {
      engine.call<Strength>({ op: "strength", password, email }).then(
        (strength) => {
          if (!stale) setAnswer({ password, email, strength });
        },
        // Advice only: without an answer the bar stays empty.
        () => {},
      );
    }, DEBOUNCE_MS);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [engine, password, email, long]);

  if (password === "") return null;
  if (!long) {
    return (
      <Typography variant="body2" color="text.secondary">
        At least {MIN_PASSWORD} characters.
      </Typography>
    );
  }
  const strength = answer !== null && answer.password === password && answer.email === email ? answer.strength : null;
  const score = strength === null ? null : Math.max(0, Math.min(4, strength.score));
  const level = score === null ? null : LEVELS[score];
  const filled = score === null ? 0 : Math.max(1, score);
  return (
    <Box sx={{ display: "flex", flexDirection: "column", gap: 0.5 }}>
      <Box sx={{ display: "flex", alignItems: "center", gap: 1 }}>
        <Box
          role="meter"
          aria-label="Password strength"
          aria-valuemin={0}
          aria-valuemax={4}
          aria-valuenow={score ?? 0}
          aria-valuetext={level?.label ?? "Checking"}
          sx={{ flex: 1, display: "grid", gridTemplateColumns: "repeat(4, 1fr)", gap: 0.5 }}
        >
          {[0, 1, 2, 3].map((i) => (
            <Box key={i} sx={{ height: 4, borderRadius: 2, bgcolor: i < filled && level ? level.color : "action.disabledBackground" }} />
          ))}
        </Box>
        <Typography variant="body2" sx={{ minWidth: 48, textAlign: "right" }}>
          {level?.label ?? ""}
        </Typography>
      </Box>
      {strength?.warning && (
        <Typography variant="body2" color="text.secondary" data-testid="strength-warning">
          {strength.warning}
        </Typography>
      )}
      {strength?.suggestions.map((s) => (
        <Typography key={s} variant="body2" color="text.secondary">
          {s}
        </Typography>
      ))}
    </Box>
  );
}
