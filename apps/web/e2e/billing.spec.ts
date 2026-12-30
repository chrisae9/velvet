// A server with billing on: what the app shows while the account has no subscription. No test here talks to Stripe: the
// accounts have no Stripe customer, so the server has nothing to ask about, and their subscriptions are written to its database.
import { randomUUID } from "node:crypto";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { Page } from "@playwright/test";
import type { Command } from "../src/core/generated/Command";
import { type VelvetServer, TEST_PASSWORD, expect, freePort, openApp, routeSync, spawnVelvetServer, test } from "./fixtures";
import { type SmtpSink, startSmtpSink } from "./smtpSink";

const DAY_MS = 24 * 60 * 60 * 1000;
const NEVER = "Subscribe to sync your tasks between devices.";
const PAUSED = "Sync is paused. Changes stay on this device until you renew.";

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

/** Runs `sql` on the server's accounts; `?` in it are `values`. */
function accounts(sql: string, ...values: (string | number)[]): void {
  const db = new DatabaseSync(path.join(server.dataDir, "velvet-server.sqlite3"));
  try {
    db.exec("PRAGMA busy_timeout = 5000");
    db.prepare(sql).run(...values);
  } finally {
    db.close();
  }
}

/** The account's subscription is paid until `days` from now. */
const paidUntil = (email: string, days: number) =>
  accounts("UPDATE accounts SET stripe_status = ?, paid_until_ms = ? WHERE email = ?", days > 0 ? "active" : "canceled", Date.now() + days * DAY_MS, email);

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

const syncStatus = (page: Page) => page.evaluate(async () => (await window.__velvet!.call<{ status: string }>({ op: "sync" })).status);
const add = (page: Page, title: string) => {
  const command: Command = { AddTask: { list: "MyTasks", parent: null, title, details: "", when: null, deadline: null, starred: false, repeat: null } };
  return page.evaluate((command) => window.__velvet!.call({ op: "exec", command }), command);
};

test("sync asks for a subscription, pauses when it ends, and goes on when it is renewed", async ({ freshPage: page }) => {
  await routeSync(page, server.url);
  await openApp(page, { paired: false });
  const email = await confirmedAccount(page);
  await page.getByTestId("list-card").first().waitFor();

  expect(await syncStatus(page)).toBe("subscription_required");
  await page.getByRole("button", { name: NEVER }).click();
  await expect(page.getByRole("dialog").getByText(NEVER)).toBeVisible();
  await page.keyboard.press("Escape");

  paidUntil(email, 30);
  expect(await syncStatus(page)).toBe("idle");

  // Read-only: nothing to send still syncs, a change waits here.
  paidUntil(email, -10);
  expect(await syncStatus(page)).toBe("idle");
  await add(page, "Waits here");
  expect(await syncStatus(page)).toBe("subscription_lapsed");
  await expect(page.getByRole("button", { name: PAUSED })).toBeVisible();
  // Off.
  paidUntil(email, -50);
  expect(await syncStatus(page)).toBe("subscription_lapsed");

  paidUntil(email, 30);
  expect(await syncStatus(page)).toBe("idle");
  await expect(page.getByRole("button", { name: PAUSED })).toHaveCount(0);
});

test("the live channel stays open while sync is paused", async ({ freshPage: page }) => {
  await routeSync(page, server.url);
  await openApp(page, { paired: false });
  const email = await confirmedAccount(page);
  paidUntil(email, -50);
  expect(await syncStatus(page)).toBe("subscription_lapsed");
  const visible = (v: boolean) =>
    page.evaluate((v) => {
      Object.defineProperty(document, "visibilityState", { value: v ? "visible" : "hidden", configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
    }, v);
  // Closed while the page is hidden; opened again for the paused account.
  await visible(false);
  await page.waitForTimeout(500);
  const opened = page.waitForRequest((r) => r.url().endsWith("/push/events"));
  await visible(true);
  await opened;
});

test("signing in to an account without a subscription says so before it asks for the key", async ({ freshPage: page, browser }) => {
  await routeSync(page, server.url);
  await openApp(page, { paired: false });
  const email = await confirmedAccount(page);
  const other = await (await browser.newContext()).newPage();
  try {
    await routeSync(other, server.url);
    await openApp(other, { paired: false });
    await other.getByRole("button", { name: "Sign in" }).click();
    await other.getByRole("textbox", { name: "Email" }).fill(email);
    await other.getByLabel("Password", { exact: true }).fill(TEST_PASSWORD);
    await other.getByRole("button", { name: "Sign in" }).click();
    await expect(other.getByText("You need a subscription to sync. Your tasks are safe on this device.")).toBeVisible();
    await other.route("**/account/api/billing/plan", (r) => r.fulfill({ status: 502, json: { error: "billing_unavailable" } }));
    await other.getByRole("button", { name: "Subscribe" }).click();
    await expect(other.getByText("Couldn't reach Stripe. Try again in a moment.")).toBeVisible();
  } finally {
    await other.context().close();
  }
});

test("the subscription pages say so on a server that sells none", async ({ freshPage: page }) => {
  await page.goto("/?test=1#/billing");
  await expect(page.getByText("This server doesn't sell subscriptions.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Retry" })).toHaveCount(0);
  await page.goto("/?test=1#/cancel");
  await page.getByRole("textbox", { name: "Email" }).fill("a@example.test");
  await page.getByRole("button", { name: "Send link" }).click();
  await expect(page.getByText("This server doesn't sell subscriptions.")).toBeVisible();
});
