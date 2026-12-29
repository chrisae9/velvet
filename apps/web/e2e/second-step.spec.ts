// Two-step sign-in: turned on in Settings with an authenticator app, asked for at sign-in, turned off again.
import type { Locator, Page } from "@playwright/test";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { TEST_PASSWORD, appCode, expect, freePort, openApp, routeSync, signUp, spawnVelvetServer, test } from "./fixtures";
import { appUrlOf } from "./ports";

const wrong = (code: string) => String((Number(code) + 500_000) % 1_000_000).padStart(6, "0");

/** (`allTextContents` here crashes Playwright's Firefox; the page itself is fine.) */
const readCodes = async (saved: Locator) => (await saved.getByRole("list").innerText()).split(/\s+/).filter((c) => c !== "");

async function openSection(page: Page): Promise<Locator> {
  await page.getByRole("button", { name: "Settings" }).click();
  await page.getByRole("dialog", { name: "Settings" }).getByRole("button", { name: "Account and devices" }).click();
  return page.getByRole("dialog", { name: "Account and devices" }).getByRole("region", { name: "Two-step sign-in" });
}

async function givePassword(page: Page, title: string, button: string) {
  const prompt = page.getByRole("dialog", { name: title });
  await prompt.getByLabel("Password").fill(TEST_PASSWORD);
  await prompt.getByRole("button", { name: button }).click();
}

test("two-step sign-in: on, signing in with a code and a recovery code, off", async ({ freshPage: a, browser }) => {
  test.slow();
  await openApp(a, { paired: false });
  const { email } = await signUp(a);
  await a.reload();
  await openApp(a);

  // On: the app's key, a wrong code, the right one, the recovery codes.
  const section = await openSection(a);
  await section.getByRole("button", { name: "Add an authenticator app" }).click();
  await givePassword(a, "Set up an authenticator app", "Continue");
  const setup = a.getByRole("dialog", { name: "Set up your authenticator app" });
  await expect(setup.getByRole("img", { name: "QR code for your authenticator app" })).toBeVisible();
  const secret = await setup.getByLabel("Key").inputValue();
  await setup.getByLabel("Code", { exact: true }).fill(wrong(appCode(secret)));
  await setup.getByRole("button", { name: "Confirm" }).click();
  await expect(setup.getByRole("alert")).toHaveText("That code isn't right.");
  await setup.getByLabel("Code", { exact: true }).fill(appCode(secret));
  await setup.getByRole("button", { name: "Confirm" }).click();
  const saved = a.getByRole("dialog", { name: "Save your recovery codes" });
  await expect(saved.getByRole("listitem")).toHaveCount(10);
  const codes = await readCodes(saved);
  // Only its button closes it.
  await a.keyboard.press("Escape");
  await expect(saved).toBeVisible();
  await saved.getByRole("button", { name: "I saved them" }).click();
  await expect(section).toContainText("On. 10 recovery codes left.");

  // Another device: the password, then the code.
  const signIn = async (code: string, refused?: string) => {
    const b = await (await browser.newContext()).newPage();
    await openApp(b, { paired: false });
    await b.getByRole("button", { name: "Sign in", exact: true }).click();
    await b.getByLabel("Email").fill(email);
    await b.getByLabel("Password").fill(TEST_PASSWORD);
    await b.getByRole("button", { name: "Sign in", exact: true }).click();
    await expect(b.getByRole("heading", { name: "Two-step sign-in" })).toBeVisible();
    if (refused !== undefined) {
      await b.getByLabel("Code", { exact: true }).fill(refused);
      await b.getByRole("button", { name: "Sign in", exact: true }).click();
      await expect(b.getByRole("alert")).toHaveText("That code isn't right.");
    }
    await b.getByLabel("Code", { exact: true }).fill(code);
    await b.getByRole("button", { name: "Sign in", exact: true }).click();
    // Past the code: what comes next is the encryption key's step, or the app.
    await expect(b.getByRole("heading", { name: "Two-step sign-in" })).toBeHidden();
    await expect(b.getByRole("alert")).toBeHidden();
    return b;
  };
  // (The code that turned it on is used up: the next one.)
  await (await signIn(appCode(secret, 1), wrong(appCode(secret)))).context().close();
  await (await signIn(codes[0]!.toUpperCase(), codes[0]!.replace(/.$/, (c) => (c === "a" ? "b" : "a")))).context().close();

  // New recovery codes, then off.
  await section.getByRole("button", { name: "New recovery codes" }).click();
  await givePassword(a, "New recovery codes", "Get new codes");
  await expect(saved.getByRole("listitem")).toHaveCount(10);
  const renewed = await readCodes(saved);
  expect(renewed).not.toContain(codes[1]);
  await saved.getByRole("button", { name: "I saved them" }).click();
  await section.getByRole("button", { name: "Turn off" }).click();
  await givePassword(a, "Turn off two-step sign-in?", "Turn off");
  await expect(section).toContainText("Ask for a passkey or a code when you sign in.");
});

test("a passkey: added, signing in with it, removed", async ({ browser, browserName }) => {
  test.skip(browserName !== "chromium", "only Chromium has a virtual authenticator");
  test.slow();
  // Browsers allow no passkeys on an IP address: this app and its server are on localhost.
  const app = appUrlOf(Number(process.env.TEST_PARALLEL_INDEX ?? "0")).replace("127.0.0.1", "localhost");
  const server = await spawnVelvetServer(await freePort(), { WEB_URL: app });
  const context = await browser.newContext({ baseURL: app });
  try {
    const a = await context.newPage();
    await routeSync(a, server.url);
    const cdp = await context.newCDPSession(a);
    await cdp.send("WebAuthn.enable");
    const { authenticatorId } = await cdp.send("WebAuthn.addVirtualAuthenticator", {
      options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
    });
    await openApp(a, { paired: false });
    const { email } = await signUp(a);
    const db = new DatabaseSync(path.join(server.dataDir, "velvet-server.sqlite3"));
    db.exec("PRAGMA busy_timeout = 5000; UPDATE accounts SET email_verified = 1");
    db.close();
    await a.reload();
    await openApp(a);

    const section = await openSection(a);
    await section.getByRole("button", { name: "Add a passkey" }).click();
    await givePassword(a, "Add a passkey", "Continue");
    const create = a.getByRole("dialog", { name: "Create your passkey" });
    // Refused (nobody there), then again.
    await cdp.send("WebAuthn.setUserVerified", { authenticatorId, isUserVerified: false });
    await create.getByRole("button", { name: "Create passkey" }).click();
    await expect(create.getByRole("alert")).toHaveText("No passkey was added. Try again.");
    await cdp.send("WebAuthn.setUserVerified", { authenticatorId, isUserVerified: true });
    await create.getByRole("button", { name: "Create passkey" }).click();
    const saved = a.getByRole("dialog", { name: "Save your recovery codes" });
    await expect(saved.getByRole("listitem")).toHaveCount(10);
    await saved.getByRole("button", { name: "I saved them" }).click();
    await expect(section.getByRole("list", { name: "Passkeys" }).getByRole("listitem")).toHaveCount(1);
    await expect(section).toContainText(/Chrome, .*Passkey · Added/);
    // The same device again.
    await section.getByRole("button", { name: "Add a passkey" }).click();
    await givePassword(a, "Add a passkey", "Continue");
    await create.getByRole("button", { name: "Create passkey" }).click();
    await expect(create.getByRole("alert")).toHaveText("You already have a passkey here.");
    await create.getByRole("button", { name: "Cancel" }).click();

    // Another browser, with the passkey synced to it.
    const { credentials } = await cdp.send("WebAuthn.getCredentials", { authenticatorId });
    expect(credentials).toHaveLength(1);
    const b = await context.browser()!.newContext({ baseURL: app }).then((c) => c.newPage());
    await routeSync(b, server.url);
    const other = await b.context().newCDPSession(b);
    await other.send("WebAuthn.enable");
    const second = await other.send("WebAuthn.addVirtualAuthenticator", {
      options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
    });
    await openApp(b, { paired: false });
    await b.getByRole("button", { name: "Sign in", exact: true }).click();
    await b.getByLabel("Email").fill(email);
    await b.getByLabel("Password").fill(TEST_PASSWORD);
    await b.getByRole("button", { name: "Sign in", exact: true }).click();
    await expect(b.getByText("Or enter a recovery code.")).toBeVisible();
    // The synced passkey arrives; one that signs wrong is refused, and the next try works.
    const good = credentials[0]!;
    const wrongKey = await b.evaluate(async () => {
      const pair = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign"]);
      return btoa(String.fromCharCode(...new Uint8Array(await crypto.subtle.exportKey("pkcs8", pair.privateKey))));
    });
    await other.send("WebAuthn.addCredential", { authenticatorId: second.authenticatorId, credential: { ...good, privateKey: wrongKey } });
    await b.getByRole("button", { name: "Use your passkey" }).click();
    await expect(b.getByRole("alert")).toHaveText("That passkey didn't work.");
    await other.send("WebAuthn.removeCredential", { authenticatorId: second.authenticatorId, credentialId: good.credentialId });
    await other.send("WebAuthn.addCredential", { authenticatorId: second.authenticatorId, credential: good });
    await b.getByRole("button", { name: "Use your passkey" }).click();
    await expect(b.getByRole("heading", { name: "Two-step sign-in" })).toBeHidden();
    await expect(b.getByRole("alert")).toBeHidden();
    await b.context().close();

    // The last one turns it off.
    await section.getByRole("button", { name: "Remove" }).click();
    await expect(a.getByRole("dialog", { name: "Remove this passkey?" })).toContainText("This turns off two-step sign-in.");
    await givePassword(a, "Remove this passkey?", "Remove");
    await expect(section).toContainText("Ask for a passkey or a code when you sign in.");
  } finally {
    await context.close();
    await server.stop();
  }
});
