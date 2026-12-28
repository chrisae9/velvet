import { useEffect, useState } from "react";
import { Alert, Box, Button, Typography } from "@mui/material";
import { openBilling } from "../app/hashRoute";
import type { Billing } from "../core/generated/Billing";
import type { Order } from "../core/generated/Order";
import type { Plan } from "../core/generated/Plan";
import type { RequestBody } from "../engine/rpc";
import { passwordErrorText } from "../account/PasswordPrompt";
import { useEngine } from "../state/EngineProvider";
import { ACTION, statusText } from "./text";

/** What the server sells; null until it answers, or if it can't. */
export function usePlan(): { plan: Plan | null; failed: unknown; retry(): void } {
  const engine = useEngine();
  const [plan, setPlan] = useState<Plan | null>(null);
  const [failed, setFailed] = useState<unknown>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    if (!engine) return;
    let stale = false;
    engine.call<Plan>({ op: "billingPlan" }).then(
      (p) => {
        if (!stale) setPlan(p);
      },
      (e: unknown) => {
        if (!stale) setFailed(e);
      },
    );
    return () => {
      stale = true;
    };
  }, [engine, attempt]);
  const retry = () => {
    setFailed(null);
    setAttempt((n) => n + 1);
  };
  return { plan, failed, retry };
}

/** Goes to Stripe's page. `busy` stays on while the browser leaves; coming back to the kept page ends it. */
export function useStripePage(onSignedOut?: () => void) {
  const engine = useEngine();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  useEffect(() => {
    const back = (e: PageTransitionEvent) => {
      if (e.persisted) location.reload(); // the billing page's sign-in is over, and the subscription may have changed
    };
    window.addEventListener("pageshow", back);
    return () => window.removeEventListener("pageshow", back);
  }, []);
  const go = async (body: RequestBody) => {
    if (!engine) return;
    setBusy(true);
    setError(null);
    try {
      const url = await engine.call<string | null>(body);
      if (url !== null) {
        location.assign(url);
        return;
      }
      onSignedOut?.();
    } catch (e) {
      setError(e);
    }
    setBusy(false);
  };
  return {
    ready: engine !== null && !busy,
    error,
    order: (order: Order) => go({ op: "billingOpen", order }),
    manage: (manage: "cancel" | "card" | null) => go({ op: "billingOpen", manage }),
  };
}

/** The account's subscription and the button that goes with it. */
export function SubscriptionStatus({ billing, plan, onSignedOut }: { billing: Billing; plan: Plan | null; onSignedOut?(): void }) {
  const { ready, error, manage } = useStripePage(onSignedOut);
  // When it was opened: a sentence with a date doesn't change under the reader.
  const [now] = useState(() => Date.now());
  const { text, bad, action } = statusText(billing, plan, now);
  const act = () => {
    if (action === "subscribe" || action === "renew") openBilling();
    else void manage(action === "resume" ? null : action);
  };
  return (
    <Box sx={{ display: "flex", flexDirection: "column", gap: 1 }}>
      <Box sx={{ display: "flex", alignItems: "center", gap: 2, flexWrap: "wrap" }}>
        <Typography sx={{ flex: 1, minWidth: 200 }} color={bad ? "error" : "text.primary"}>
          {text}
        </Typography>
        {action !== null && (
          <Button variant="outlined" disabled={!ready} onClick={act}>
            {ACTION[action]}
          </Button>
        )}
      </Box>
      {error !== null && <Alert severity="error">{passwordErrorText(error)}</Alert>}
    </Box>
  );
}
