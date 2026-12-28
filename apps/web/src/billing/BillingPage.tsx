import { useCallback, useEffect, useState } from "react";
import { Alert, Box, Button, Checkbox, CircularProgress, FormControl, FormControlLabel, InputLabel, Link, MenuItem, Radio, RadioGroup, Select, TextField, Typography } from "@mui/material";
import { ResendEmail } from "../account/AccountDialog";
import { passwordErrorText } from "../account/PasswordPrompt";
import { SignInFlow } from "../account/SignInFlow";
import type { Billing } from "../core/generated/Billing";
import type { Plan } from "../core/generated/Plan";
import { type DeviceMode, EngineError, type Me } from "../engine/rpc";
import { OnboardingCard } from "../onboarding/Welcome";
import { useEngine } from "../state/EngineProvider";
import { SubscriptionStatus, usePlan, useStripePage } from "./Subscription";
import { ELSEWHERE, ENCRYPTED, FREE, HEADING, type Interval, NOT_THERE, WHERE, choiceText, consentText, countryName, isRunning, offerText } from "./text";

/** How often, and how many times, the account is read again after Stripe's page: Stripe tells the server a moment later. */
const RECHECK_MS = 2000;
const RECHECKS = 15;

const codeOf = (e: unknown) => (e instanceof EngineError ? e.code : undefined);

function errorText(e: unknown): string {
  switch (codeOf(e)) {
    case "billing_unavailable":
      return "Couldn't reach Stripe. Try again in a moment.";
    case "code_invalid":
      return "This link is no longer valid.";
    case "already_subscribed":
      return "You already have a subscription.";
    case "country_unavailable":
      return NOT_THERE;
    case "not_found":
      return "This server doesn't sell subscriptions.";
    default:
      return passwordErrorText(e);
  }
}

/** Who the page is for: `none`, nobody is signed in; `unconfirmed`, the address isn't confirmed yet. */
type Who = Me | "none" | "unconfirmed" | null;

/**
 * `#/billing`: subscribe, or see and manage the subscription. `back`: from Stripe's page. `code`: from a free link. It
 * works on a device that isn't signed in too, with a sign-in of its own that this device doesn't keep.
 */
export function BillingPage({ back, code, mode, onLeave }: { back: boolean; code: string | null; mode: DeviceMode | undefined; onLeave(): void }) {
  const engine = useEngine();
  const { plan, failed, retry } = usePlan();
  const [who, setWho] = useState<Who>(null);
  const [error, setError] = useState<unknown>(null);
  const [checks, setChecks] = useState(0);

  const read = useCallback(async () => {
    if (!engine) return;
    try {
      const me = await engine.call<Me | null>({ op: "billingMe" });
      setWho(me ?? "none");
      setError(null);
    } catch (e) {
      const kind = e instanceof EngineError ? e.kind : null;
      if (kind === "email_unconfirmed") setWho("unconfirmed");
      else if (kind === "signed_out") setWho("none");
      else setError(e);
    }
  }, [engine]);

  useEffect(() => {
    void read(); // eslint-disable-line react-hooks/set-state-in-effect
  }, [read]);

  // Back from Stripe's page the server may not know yet.
  const signedIn = who !== null && typeof who !== "string";
  const rechecking = back && signedIn && checks < RECHECKS;
  useEffect(() => {
    if (!rechecking) return;
    const timer = setTimeout(() => {
      void read().then(() => setChecks((n) => n + 1));
    }, RECHECK_MS);
    return () => clearTimeout(timer);
  }, [rechecking, checks, read]);

  const leave = () => {
    engine?.call({ op: "billingLeave" }).catch(() => {});
    engine?.call({ op: "sync" }).catch(() => {});
    onLeave();
  };
  const signedOut = () => setWho("none");

  const billing = signedIn ? who.billing : undefined;
  const running = billing !== undefined && isRunning(billing);
  const close = (label: string) => (
    <Box sx={{ display: "flex", justifyContent: "flex-end" }}>
      <Button onClick={leave}>{label}</Button>
    </Box>
  );

  let body;
  if (failed !== null || (error !== null && who === null)) {
    const e = failed ?? error;
    const again = () => {
      retry();
      setError(null);
      void read();
    };
    body = (
      <>
        <Alert
          severity="error"
          action={
            codeOf(e) !== "not_found" && (
              <Button color="inherit" size="small" onClick={again}>
                Retry
              </Button>
            )
          }
        >
          {errorText(e)}
        </Alert>
        {close("Back to Velvet")}
      </>
    );
  } else if (who === null || plan === null) {
    body = <CircularProgress size={24} aria-label="Loading" />;
  } else if (who === "none") {
    body = <SignIn code={code} canCreate={mode === "welcome" || mode === "local"} onSignedIn={() => void read()} onLeave={leave} />;
  } else if (who === "unconfirmed") {
    body = <Unconfirmed onRetry={read} onLeave={leave} />;
  } else if (billing === undefined) {
    body = (
      <>
        <Alert severity="error">This server doesn&apos;t sell subscriptions.</Alert>
        {close("Back to Velvet")}
      </>
    );
  } else if (running) {
    body = (
      <>
        <SubscriptionStatus billing={billing} plan={plan} onSignedOut={signedOut} />
        <Email email={who.email} />
        {close("Continue")}
      </>
    );
  } else if (back) {
    body = (
      <>
        {rechecking ? (
          <Box role="status" sx={{ display: "flex", alignItems: "center", gap: 1.5 }}>
            <CircularProgress size={20} />
            <Typography>Waiting for Stripe…</Typography>
          </Box>
        ) : (
          <>
            <Typography>Stripe hasn&apos;t confirmed a subscription yet.</Typography>
            <Box>
              <Button variant="outlined" onClick={() => setChecks(0)}>
                Check again
              </Button>
            </Box>
          </>
        )}
        {close("Continue")}
      </>
    );
  } else {
    body = <PlanForm key={who.email} plan={plan} billing={billing} code={code} email={who.email} onSignedOut={signedOut} onLeave={leave} />;
  }
  return <OnboardingCard title={running || back ? "Subscription" : HEADING}>{body}</OnboardingCard>;
}

const Email = ({ email }: { email: string }) => (
  <Typography variant="body2" color="text.secondary" sx={{ overflowWrap: "anywhere" }}>
    Signed in as {email}
  </Typography>
);

function SignIn({ code, canCreate, onSignedIn, onLeave }: { code: string | null; canCreate: boolean; onSignedIn(): void; onLeave(): void }) {
  const engine = useEngine();
  const [creating, setCreating] = useState(false);
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  if (creating) return <SignInFlow start="create" onDone={onSignedIn} onBack={() => setCreating(false)} />;
  const submit = async () => {
    if (!engine) return;
    setBusy(true);
    setError(null);
    try {
      await engine.call({ op: "billingLogin", email, password });
      onSignedIn();
    } catch (e) {
      setError(e);
      setBusy(false);
    }
  };
  return (
    <Box
      component="form"
      noValidate
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
      sx={{ display: "flex", flexDirection: "column", gap: 1.5 }}
    >
      {code !== null && <Typography>{FREE}</Typography>}
      <Typography component="h2" variant="subtitle1">
        Sign in to continue
      </Typography>
      <TextField label="Email" type="email" autoComplete="username" value={email} onChange={(e) => setEmail(e.target.value)} fullWidth size="small" autoFocus disabled={busy} />
      <TextField label="Password" type="password" autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)} fullWidth size="small" disabled={busy} />
      {error !== null && <Alert severity="error">{errorText(error)}</Alert>}
      <Box sx={{ display: "flex", gap: 1, justifyContent: "flex-end", flexWrap: "wrap" }}>
        <Button onClick={onLeave} disabled={busy}>
          Cancel
        </Button>
        {canCreate && (
          <Button onClick={() => setCreating(true)} disabled={busy}>
            Create account
          </Button>
        )}
        <Button type="submit" variant="contained" disabled={!engine || busy || email.trim() === "" || password === ""}>
          Sign in
        </Button>
      </Box>
    </Box>
  );
}

/** Nothing can be ordered before the address is confirmed: the emailed link may open in another tab. */
function Unconfirmed({ onRetry, onLeave }: { onRetry(): Promise<void>; onLeave(): void }) {
  const [asked, setAsked] = useState(false);
  return (
    <>
      <Typography>Open the link we emailed you, then continue here.</Typography>
      {asked && <Alert severity="info">Your email isn&apos;t confirmed yet.</Alert>}
      <ResendEmail email="your address" />
      <Box sx={{ display: "flex", gap: 1, justifyContent: "flex-end" }}>
        <Button onClick={onLeave}>Not now</Button>
        <Button variant="contained" onClick={() => void onRetry().then(() => setAsked(true))}>
          Continue
        </Button>
      </Box>
    </>
  );
}

function PlanForm({ plan, billing, code, email, onSignedOut, onLeave }: { plan: Plan; billing: Billing; code: string | null; email: string; onSignedOut(): void; onLeave(): void }) {
  const { ready, error, order } = useStripePage(onSignedOut);
  const [interval, setInterval] = useState<Interval>("month");
  const [country, setCountry] = useState("");
  const [agreed, setAgreed] = useState(false);
  const [now] = useState(() => Date.now());
  const kind = code !== null ? "free" : billing.trial_used || plan.trial_days === 0 ? "paid" : "trial";
  const offer = offerText(plan, interval, kind, now);
  const sold = plan.countries === null || plan.countries.includes(country);
  const link = (text: string, href: string | null) =>
    href === null ? (
      text
    ) : (
      <Link href={href} target="_blank" rel="noopener">
        {text}
      </Link>
    );
  return (
    <Box
      component="form"
      noValidate
      onSubmit={(e) => {
        e.preventDefault();
        void order({ interval, consent: consentText(offer), code, country: plan.countries === null ? null : country });
      }}
      sx={{ display: "flex", flexDirection: "column", gap: 2 }}
    >
      <Typography color="text.secondary">{ENCRYPTED}</Typography>
      {plan.countries !== null && (
        <FormControl size="small" fullWidth>
          <InputLabel id="billing-country">{WHERE}</InputLabel>
          <Select labelId="billing-country" label={WHERE} value={country} onChange={(e) => setCountry(e.target.value)}>
            {plan.countries.map((c) => (
              <MenuItem key={c} value={c}>
                {countryName(c)}
              </MenuItem>
            ))}
            <MenuItem value="other">{ELSEWHERE}</MenuItem>
          </Select>
        </FormControl>
      )}
      {!sold && country !== "" && <Alert severity="info">{NOT_THERE}</Alert>}
      {sold && (
        <>
          {kind !== "free" && (
            <RadioGroup
              aria-label="Plan"
              value={interval}
              onChange={(e) => {
                setInterval(e.target.value as Interval);
                setAgreed(false); // they agreed to the other price
              }}
            >
              {(["month", "year"] as const).map((i) => (
                <FormControlLabel key={i} value={i} control={<Radio />} label={choiceText(plan, i)} />
              ))}
            </RadioGroup>
          )}
          <Box>
            <Typography sx={{ fontWeight: "bold" }}>{offer.terms}</Typography>
            {offer.more.map((t) => (
              <Typography key={t}>{t}</Typography>
            ))}
          </Box>
          <FormControlLabel
            control={<Checkbox checked={agreed} onChange={(e) => setAgreed(e.target.checked)} />}
            label={
              <>
                {offer.agree}
                {link("terms", plan.terms)} and {link("refund policy", plan.refund_policy)}.
              </>
            }
          />
        </>
      )}
      {error !== null && <Alert severity="error">{errorText(error)}</Alert>}
      <Email email={email} />
      <Box sx={{ display: "flex", gap: 1, justifyContent: "flex-end" }}>
        <Button onClick={onLeave}>Not now</Button>
        <Button type="submit" variant="contained" disabled={!ready || !sold || !agreed}>
          {offer.button}
        </Button>
      </Box>
    </Box>
  );
}
