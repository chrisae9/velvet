import { useEffect, useRef, useState } from "react";
import { Alert, Box, Button, Link, Typography } from "@mui/material";
import { openBilling } from "../app/hashRoute";
import type { Order } from "../core/generated/Order";
import type { Plan } from "../core/generated/Plan";
import { type BillingSession, EngineError, type Me, type RequestBody, TERMS_CHANGED } from "../engine/rpc";
import { passwordErrorText } from "../account/PasswordPrompt";
import { useEngine } from "../state/EngineProvider";
import { ACTION, WITHDRAW, statusText } from "./text";

/** What the server sells; null until it answers, or if it can't. */
export function usePlan(session: BillingSession | null): { plan: Plan | null; failed: unknown; retry(): void } {
  const engine = useEngine();
  const [plan, setPlan] = useState<Plan | null>(null);
  const [failed, setFailed] = useState<unknown>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    if (!engine) return;
    let stale = false;
    engine.call<Plan>({ op: "billingPlan", session }).then(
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
  }, [engine, session, attempt]);
  const retry = () => {
    setFailed(null);
    setAttempt((n) => n + 1);
  };
  return { plan, failed, retry };
}

/** Whose subscription a page shows, and the page's own sign-in for it (null: this device's). */
export type Subscriber = { me: Me; session: BillingSession | null };

/**
 * Goes to Stripe's page, for the account and terms on this page only. It isn't `ready` while the browser leaves.
 * `onStale`: they changed, or nobody is signed in any more.
 */
export function useStripePage({ me, session }: Subscriber, plan: Plan | null, onStale?: () => void) {
  const engine = useEngine();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const left = useRef(false);
  useEffect(() => {
    // The browser kept this page while Stripe's was open: the subscription may have changed.
    const back = (e: PageTransitionEvent) => {
      if (e.persisted && left.current) location.reload();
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
        // This page's sign-in has done its work.
        if (session !== null) await engine.call({ op: "billingLogout", session }).catch(() => {});
        left.current = true;
        location.assign(url);
        return;
      }
      onStale?.();
    } catch (e) {
      setError(e);
      if (e instanceof EngineError && (e.code === TERMS_CHANGED || e.kind === "signed_out")) onStale?.();
    }
    setBusy(false);
  };
  const shown = { clientId: me.client_id, trialUsed: me.billing?.trial_used ?? false, plan };
  return {
    ready: engine !== null && !busy,
    error,
    order: (order: Order) => go({ op: "billingOpen", session, shown, order }),
    manage: (manage: "cancel" | "card" | null) => go({ op: "billingOpen", session, shown, manage }),
  };
}

/** The account's subscription and the button that goes with it. */
export function SubscriptionStatus({ of, plan, onStale }: { of: Subscriber; plan: Plan | null; onStale?(): void }) {
  const { ready, error, manage } = useStripePage(of, plan, onStale);
  // When it was opened: a sentence with a date doesn't change under the reader.
  const [now] = useState(() => Date.now());
  if (of.me.billing === undefined) return null;
  const { text, bad, action } = statusText(of.me.billing, plan, now);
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
      {of.me.billing.status !== "none" && !of.me.billing.free && (
        <Link href="#/withdraw" variant="body2" sx={{ alignSelf: "flex-start" }}>
          {WITHDRAW.title}
        </Link>
      )}
      {error !== null && <Alert severity="error">{passwordErrorText(error)}</Alert>}
    </Box>
  );
}
