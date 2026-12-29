import { type ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { Alert, Box, Button, Checkbox, CircularProgress, FormControl, FormControlLabel, InputLabel, Link, MenuItem, Radio, RadioGroup, Select, TextField, Typography } from "@mui/material";
import { ResendEmail } from "../account/AccountDialog";
import { passwordErrorText } from "../account/PasswordPrompt";
import { CodeForm, needsCode } from "../account/CodeForm";
import { ForgotPassword } from "../account/ForgotPassword";
import { SignInFlow } from "../account/SignInFlow";
import type { Plan } from "../core/generated/Plan";
import { type BillingSession, type DeviceMode, EngineError, type Me, type Second, type ServerInfo } from "../engine/rpc";
import { openBilling } from "../app/hashRoute";
import { ownSyncUrl } from "../lib/server";
import { OnboardingCard } from "../onboarding/Welcome";
import { useEngine } from "../state/EngineProvider";
import { type Subscriber, SubscriptionStatus, usePlan, useStripePage } from "./Subscription";
import { CANCEL, COMING_SOON, ELSEWHERE, ENCRYPTED, FREE, HEADING, type Interval, NOT_THERE, NO_SALES, NO_STRIPE, SELF_HOST, WHERE, WITHDRAW, choiceText, consentText, countryName, isRunning, offerText } from "./text";

/** How often, and how many times, the account is read again after Stripe's page: Stripe tells the server a moment later. */
const RECHECK_MS = 2000;
const RECHECKS = 15;

const codeOf = (e: unknown) => (e instanceof EngineError ? e.code : undefined);

const NotThere = () => (
  <>
    {NOT_THERE}
    <Link href={SELF_HOST} target="_blank" rel="noopener">
      self-host Velvet
    </Link>
    .
  </>
);

function errorText(e: unknown): ReactNode {
  switch (codeOf(e)) {
    case "billing_unavailable":
      return NO_STRIPE;
    case "code_invalid":
      return "This link is no longer valid.";
    case "already_subscribed":
      return "You already have a subscription.";
    case "country_unavailable":
      return <NotThere />;
    case "not_found":
      return NO_SALES;
    default:
      return passwordErrorText(e);
  }
}

/** Ends a page's sign-in, also while the page goes. */
const logout = (x: BillingSession) => {
  fetch(`${x.server}/account/api/logout`, { method: "POST", headers: { Authorization: `Bearer ${x.token}` }, keepalive: true }).catch(() => {});
};

/** Who the page is for: `none`, nobody is signed in; `unconfirmed`, the address isn't confirmed yet. */
type Who = Me | "none" | "unconfirmed" | null;

/**
 * `#/billing`: subscribe, or see and manage the subscription. `back`: from Stripe's page. `code`: from a free link. It
 * works on a device that isn't signed in too, with a sign-in of its own that ends with the page.
 */
export function BillingPage({ back, code, mode, onLeave }: { back: boolean; code: string | null; mode: DeviceMode | undefined; onLeave(): void }) {
  const engine = useEngine();
  // This page's own sign-in; null: this device's.
  const [session, setSession] = useState<BillingSession | null>(null);
  const { plan, failed, retry } = usePlan(session);
  const [who, setWho] = useState<Who>(null);
  const [error, setError] = useState<unknown>(null);
  const [checks, setChecks] = useState(0);

  const read = useCallback(async () => {
    if (!engine) return;
    try {
      const me = await engine.call<Me | null>({ op: "billingMe", session });
      setWho(me ?? "none");
      setError(null);
    } catch (e) {
      const kind = e instanceof EngineError ? e.kind : null;
      if (kind === "email_unconfirmed") setWho("unconfirmed");
      else if (kind === "signed_out") {
        setSession(null);
        setWho("none");
      }
      else setError(e);
    }
  }, [engine, session]);

  // The sign-in ends when the page goes, however it goes. (`keepalive`: the worker may be gone by then.)
  const own = useRef<BillingSession | null>(null);
  const gone = useRef(false);
  const signedInHere = (x: BillingSession) => {
    // Left while the sign-in was under way.
    if (gone.current) return logout(x);
    own.current = x;
    setSession(x);
  };
  useEffect(() => {
    const shown = () => {
      gone.current = false;
    };
    const end = () => {
      gone.current = true;
      const x = own.current;
      if (x === null) return;
      own.current = null;
      logout(x);
      // The browser may keep the page and show it again.
      setSession(null);
      setWho("none");
    };
    shown();
    window.addEventListener("pageshow", shown);
    window.addEventListener("pagehide", end);
    return () => {
      window.removeEventListener("pageshow", shown);
      window.removeEventListener("pagehide", end);
      end();
    };
  }, []);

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
    engine?.call({ op: "sync" }).catch(() => {});
    onLeave();
  };
  const reread = () => {
    retry();
    void read();
  };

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
    body = <SignIn back={back} code={code} canCreate={mode === "welcome" || mode === "local"} onSignedIn={signedInHere} onCreated={() => void read()} onLeave={leave} />;
  } else if (who === "unconfirmed") {
    body = <Unconfirmed onRetry={read} onLeave={leave} />;
  } else if (billing === undefined) {
    body = (
      <>
        <Alert severity="error">{NO_SALES}</Alert>
        {close("Back to Velvet")}
      </>
    );
  } else if (running) {
    body = (
      <>
        <SubscriptionStatus of={{ me: who, session }} plan={plan} onStale={reread} />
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
            <Box sx={{ display: "flex", gap: 1 }}>
              <Button variant="outlined" onClick={() => setChecks(0)}>
                Check again
              </Button>
              <Button onClick={openBilling}>See the plans</Button>
            </Box>
          </>
        )}
        {close("Continue")}
      </>
    );
  } else {
    body = <PlanForm key={who.client_id} of={{ me: who, session }} plan={plan} code={code} onStale={reread} onLeave={leave} />;
  }
  return <OnboardingCard title={running || back ? "Subscription" : HEADING}>{body}</OnboardingCard>;
}

const Email = ({ email }: { email: string }) => (
  <Typography variant="body2" color="text.secondary" sx={{ overflowWrap: "anywhere" }}>
    Signed in as {email}
  </Typography>
);

function SignIn({
  back,
  code,
  canCreate,
  onSignedIn,
  onCreated,
  onLeave,
}: {
  back: boolean;
  code: string | null;
  canCreate: boolean;
  onSignedIn(s: BillingSession): void;
  onCreated(): void;
  onLeave(): void;
}) {
  const engine = useEngine();
  const [creating, setCreating] = useState(false);
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  // The password was right; the account asks for a code too.
  const [second, setSecond] = useState(false);
  // Whether the server takes new people without a free link; null until it has answered.
  const [open, setOpen] = useState<boolean | null>(null);
  useEffect(() => {
    if (!engine) return;
    let stale = false;
    engine.call<ServerInfo>({ op: "serverInfo", server: ownSyncUrl(location.origin) }).then(
      (i) => {
        if (!stale) setOpen(i.signup !== "closed");
      },
      () => {
        if (!stale) setOpen(true); // making the account says what is wrong
      },
    );
    return () => {
      stale = true;
    };
  }, [engine]);
  if (creating) return <SignInFlow start="create" freeCode={code} onDone={onCreated} onBack={() => setCreating(false)} />;
  const submit = async (second: Second = {}) => {
    if (!engine) return;
    setBusy(true);
    setError(null);
    try {
      onSignedIn(await engine.call<BillingSession>({ op: "billingLogin", email, password, ...second }));
      setBusy(false);
    } catch (e) {
      if (needsCode(e)) setSecond(true);
      else setError(e);
      setBusy(false);
    }
  };
  if (second) {
    return (
      <CodeForm
        server={null}
        email={email}
        password={password}
        busy={busy}
        error={error !== null && <Alert severity="error">{errorText(error)}</Alert>}
        onSubmit={(s) => void submit(s)}
        onBack={() => {
          setSecond(false);
          setError(null);
        }}
      />
    );
  }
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
      {code === null && open === false && canCreate && <Alert severity="info">{COMING_SOON}</Alert>}
      <Typography component="h2" variant="subtitle1">
        {back ? "Sign in to see your subscription" : "Sign in to continue"}
      </Typography>
      <TextField label="Email" type="email" autoComplete="username" value={email} onChange={(e) => setEmail(e.target.value)} fullWidth size="small" autoFocus disabled={busy} />
      <TextField label="Password" type="password" autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)} fullWidth size="small" disabled={busy} />
      <ForgotPassword key={email} server={null} email={email} disabled={busy} onError={setError} />
      {error !== null && <Alert severity="error">{errorText(error)}</Alert>}
      <Box sx={{ display: "flex", gap: 1, justifyContent: "flex-end", flexWrap: "wrap" }}>
        <Button onClick={onLeave} disabled={busy}>
          Cancel
        </Button>
        {canCreate && (code !== null || open === true) && (
          <Button onClick={() => setCreating(true)} disabled={busy}>
            Create account
          </Button>
        )}
        <Button type="submit" variant="contained" disabled={!engine || busy || email.trim() === "" || password === ""}>
          Sign in
        </Button>
      </Box>
      <Box sx={{ display: "flex", columnGap: 2, flexWrap: "wrap" }}>
        <Link href="#/cancel" variant="body2">
          {CANCEL.link}
        </Link>
        <Link href="#/withdraw" variant="body2">
          {WITHDRAW.title}
        </Link>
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

function PlanForm({ of, plan, code, onStale, onLeave }: { of: Subscriber; plan: Plan; code: string | null; onStale(): void; onLeave(): void }) {
  const [interval, setInterval] = useState<Interval>("month");
  const [country, setCountry] = useState("");
  const [agreed, setAgreed] = useState(false);
  const [now, setNow] = useState(() => Date.now());
  const { ready, error, order } = useStripePage(of, plan, () => {
    setAgreed(false);
    onStale();
  });
  const kind = code !== null ? "free" : of.me.billing?.trial_used || plan.trial_days === 0 ? "paid" : "trial";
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
  const submit = (today: number) => {
    // Open since yesterday: the dates have moved, so they agree again.
    if (consentText(offerText(plan, interval, kind, today)) !== consentText(offer)) {
      setNow(today);
      setAgreed(false);
      return;
    }
    void order({ interval, consent: consentText(offer), code, country: plan.countries === null ? null : country });
  };
  return (
    <Box
      component="form"
      noValidate
      onSubmit={(e) => {
        e.preventDefault();
        submit(new Date().getTime());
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
      {!sold && country !== "" && (
        <Alert severity="info">
          <NotThere />
        </Alert>
      )}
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
      <Email email={of.me.email} />
      <Box sx={{ display: "flex", gap: 1, justifyContent: "flex-end" }}>
        <Button onClick={onLeave}>Not now</Button>
        <Button type="submit" variant="contained" disabled={!ready || !sold || !agreed}>
          {offer.button}
        </Button>
      </Box>
    </Box>
  );
}
