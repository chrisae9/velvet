// The billing page, on a real server with billing on. Only what needs Stripe is stood in for: the prices, and the
// addresses of its pages. Subscriptions are written to the server's database.
import { randomUUID } from "node:crypto";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { Page } from "@playwright/test";
import { type VelvetServer, TEST_PASSWORD, expect, freePort, openApp, routeSync, spawnVelvetServer, test } from "./fixtures";
import { type SmtpSink, startSmtpSink } from "./smtpSink";

const DAY_MS = 24 * 60 * 60 * 1000;
const STRIPE = "https://stripe.example.test/page";
const PLAN = {
  month: { amount: 299, currency: "usd" },
  year: { amount: 2999, currency: "usd" },
  trial_days: 14,
  refund_days: 14,
  countries: ["US"],
  terms: "https://example.test/terms",
  refund_policy: "https://example.test/refunds",
};

let sink: SmtpSink;
let server: VelvetServer;

test.beforeEach(async () => {
  sink = await startSmtpSink();
  server = await spawnVelvetServer(await freePort(), {
    SMTP_URL: `smtp://127.0.0.1:${sink.port}`,
    SMTP_FROM: "Velvet <velvet@example.test>",
    STRIPE_KEY: "rk_test_none",
    STRIPE_WEBHOOK_SECRET: "whsec_none",
    STRIPE_PRICE_MONTH: "price_month",
    STRIPE_PRICE_YEAR: "price_year",
    SUPPORT_EMAIL: "help@example.test",
  });
});

test.afterEach(async () => {
  await server.stop();
  await sink.stop();
});

function accounts<T>(sql: string, ...values: (string | number)[]): T[] {
  const db = new DatabaseSync(path.join(server.dataDir, "velvet-server.sqlite3"));
  try {
    db.exec("PRAGMA busy_timeout = 5000");
    return db.prepare(sql).all(...values) as T[];
  } finally {
    db.close();
  }
}

const subscribe = (email: string, status: string, days: number, ends = 0) =>
  accounts(
    "UPDATE accounts SET stripe_status = ?, billing_interval = 'month', billing_ends = ?, trial_used = 1, paid_until_ms = ? WHERE email = ?",
    status,
    ends,
    Date.now() + days * DAY_MS,
    email,
  );

const sessions = (email: string) => accounts<{ n: number }>("SELECT COUNT(*) AS n FROM sessions s JOIN accounts a ON a.id = s.account_id WHERE a.email = ?", email)[0]!.n;

/** `page` on the server, with Stripe's part stood in for; the bodies sent for its pages. */
async function open(page: Page): Promise<{ checkout: unknown[]; portal: unknown[] }> {
  const sent = { checkout: [] as unknown[], portal: [] as unknown[] };
  await routeSync(page, server.url);
  await page.route("**/account/api/billing/plan", (r) => r.fulfill({ json: PLAN }));
  for (const which of ["checkout", "portal"] as const)
    await page.route(`**/account/api/billing/${which}`, (r) => {
      sent[which].push(r.request().postDataJSON());
      return r.fulfill({ json: { url: STRIPE } });
    });
  await page.route(`${STRIPE}*`, (r) => r.fulfill({ contentType: "text/html", body: "<h1>Stripe</h1>" }));
  await openApp(page, { paired: false });
  return sent;
}

/** A new account with a confirmed address, signed in on `page`. */
async function confirmedAccount(page: Page): Promise<string> {
  const email = `t-${randomUUID()}@example.test`;
  await page.evaluate(
    async ([email, password]) => {
      const velvet = window.__velvet!;
      await velvet.call({ op: "signup", server: `${location.origin}/sync`, email, password, invite: null });
      await velvet.call({ op: "signInContinue", choice: "words_saved" });
    },
    [email, TEST_PASSWORD] as const,
  );
  accounts("UPDATE accounts SET email_verified = 1 WHERE email = ?", email);
  return email;
}

const go = (page: Page, hash: string) =>
  page.evaluate((hash) => {
    location.hash = hash;
  }, hash);

const button = (page: Page, name: string) => page.getByRole("button", { name, exact: true });

async function liveIn(page: Page, country: string) {
  await page.getByRole("combobox", { name: "Where do you live?" }).click();
  await page.getByRole("option", { name: country }).click();
}

test("from Settings to Stripe's page: the terms, the country, and the agreement", async ({ freshPage: page }) => {
  const sent = await open(page);
  await confirmedAccount(page);
  await page.getByTestId("list-card").first().waitFor();
  await page.evaluate(() => window.__velvet!.call({ op: "sync" }));
  await page.getByRole("button", { name: "Subscribe to sync your tasks between devices." }).click();
  await button(page, "Subscribe").click();

  await expect(page.getByRole("heading", { name: "Sync your tasks across devices" })).toBeVisible();
  const pay = button(page, "Continue to payment");
  await expect(pay).toBeDisabled();
  await liveIn(page, "Somewhere else");
  await expect(page.getByText("Sync isn't available in your country yet.")).toBeVisible();
  await expect(page.getByRole("checkbox")).toHaveCount(0);
  await expect(pay).toBeDisabled();
  await liveIn(page, "United States");

  const agree = page.getByRole("checkbox");
  await expect(agree).not.toBeChecked();
  await expect(pay).toBeDisabled();
  await agree.check();
  // Another price is another agreement.
  await page.getByRole("radio", { name: "$29.99 a year (save 16%)" }).check();
  await expect(agree).not.toBeChecked();
  await page.getByRole("radio", { name: "$2.99 a month" }).check();
  await expect(agree).not.toBeChecked();
  await expect(page.getByText(/^Free for 14 days\. Then \$2\.99 on .+, and every month until you cancel\.$/)).toBeVisible();
  await agree.check();
  await pay.click();
  await page.waitForURL(STRIPE);
  expect(sent.checkout).toEqual([{ interval: "month", code: null, country: "US", consent: expect.stringMatching(/^Free for 14 days\. Then \$2\.99 on .+ I agree to pay \$2\.99 a month after the trial until I cancel, and to the terms and refund policy\.$/) }]);
});

test("back from Stripe it waits for the server to hear of it", async ({ freshPage: page }) => {
  await open(page);
  const email = await confirmedAccount(page);
  await go(page, "#/billing/done");
  await expect(page.getByText("Waiting for Stripe…")).toBeVisible();
  subscribe(email, "trialing", 14);
  await expect(page.getByText(/^Trial ends .+\. Then \$2\.99 a month\.$/)).toBeVisible();
  await button(page, "Continue").click();
  await expect(page.getByTestId("list-card").first()).toBeVisible();
  await expect.poll(() => page.evaluate(async () => (await window.__velvet!.call<{ status: string }>({ op: "sync" })).status)).toBe("idle");
});

test("Settings shows the subscription and opens Stripe at the right step", async ({ freshPage: page }) => {
  const sent = await open(page);
  const email = await confirmedAccount(page);
  const cases: [string, number, number, RegExp, string, unknown][] = [
    ["active", 30, 0, /^Renews .+ for \$2\.99\.$/, "Cancel subscription", "cancel"],
    ["active", 30, 1, /^Cancelled\. Sync works until .+\.$/, "Resume", null],
    ["past_due", -1, 0, /^Payment failed\. Update your card to keep syncing\.$/, "Update card", "card"],
  ];
  for (const [status, days, ends, text, action, step] of cases) {
    subscribe(email, status, days, ends);
    await openApp(page, { paired: false });
    await button(page, "Settings").click();
    await button(page, "Account and devices").click();
    const section = page.getByRole("region", { name: "Subscription" });
    await expect(section.getByText(text)).toBeVisible();
    await section.getByRole("button", { name: action }).click();
    await page.waitForURL(STRIPE);
    expect(sent.portal.pop()).toEqual({ open: step });
  }
});

test("someone who isn't signed in can manage a lapsed subscription, and nothing stays behind", async ({ freshPage: page, browser }) => {
  await open(page);
  const email = await confirmedAccount(page);
  subscribe(email, "canceled", -50);
  const before = sessions(email);
  const other = await (await browser.newContext()).newPage();
  try {
    const sent = await open(other);
    await go(other, "#/billing");
    await other.getByRole("textbox", { name: "Email" }).fill(email);
    await other.getByLabel("Password", { exact: true }).fill("not the password");
    await button(other, "Sign in").click();
    await expect(other.getByRole("alert")).toBeVisible();
    await other.getByLabel("Password", { exact: true }).fill(TEST_PASSWORD);
    await button(other, "Sign in").click();
    await liveIn(other, "United States");
    // The trial was used: it charges today.
    await expect(other.getByText("$2.99 today, and every month until you cancel.")).toBeVisible();
    expect(sessions(email)).toBe(before + 1);
    await other.getByRole("checkbox").check();
    await button(other, "Continue to payment").click();
    await other.waitForURL(STRIPE);
    expect(sent.checkout).toHaveLength(1);
    expect(sessions(email)).toBe(before);
    await openApp(other, { paired: false });
    expect(await other.evaluate(() => window.__velvet!.call({ op: "deviceMode" }))).toBe("welcome");
  } finally {
    await other.context().close();
  }
});

test("a free link asks for no card", async ({ freshPage: page }) => {
  const sent = await open(page);
  await confirmedAccount(page);
  await go(page, "#/free/FRIENDS-26");
  await liveIn(page, "United States");
  await expect(page.getByText("Free. No card needed.")).toBeVisible();
  await expect(page.getByRole("radio")).toHaveCount(0);
  await expect(page.getByText("$")).toHaveCount(0);
  await page.getByRole("checkbox").check();
  await button(page, "Continue").click();
  await page.waitForURL(STRIPE);
  expect(sent.checkout).toEqual([expect.objectContaining({ code: "FRIENDS-26", consent: "Free. No card needed. Start now. I agree to the terms and refund policy." })]);
});

test("deleting the account warns about the subscription first", async ({ freshPage: page }) => {
  await open(page);
  const email = await confirmedAccount(page);
  subscribe(email, "trialing", 14);
  await openApp(page, { paired: false });
  await button(page, "Settings").click();
  await button(page, "Account and devices").click();
  await button(page, "Delete account").click();
  await expect(page.getByRole("dialog", { name: "Delete account?" }).getByRole("alert")).toContainText(/trial|subscription/i);
});
