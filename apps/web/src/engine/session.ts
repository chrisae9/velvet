// The scheduler's sync attempt through the account's session, with the pending-key settle and the moved check. What a
// failure means is the core's answer (`whySyncFailed`), the same in every app. Pure: the core and the settings come in
// as deps, so Vitest runs it.

import type { ErrorBody } from "../core/generated/ErrorBody";
import type { JoinMode } from "../core/generated/JoinMode";
import type { Me } from "../core/generated/Me";
import type { SyncFailure } from "../core/generated/SyncFailure";
import { type DeviceMode, type SyncState, toErrorBody } from "./rpc";
import type { AccountRecord, PendingKey, Settings } from "./settings";

/** The core's session config: `{server, token, client_id, key, key_format}`. */
export type SessionConfig = { server: string; token: string; client_id: string; key: string; key_format: 2 };

/** velvet-core's `rotation::pending_outcome`: what becomes of a pending key once the account's client id is known. */
export function pendingOutcome(pending: string, old: string, aborted: boolean, now: string | null): "adopt" | "drop" | "keep" {
  if (now !== null && now === pending) return "adopt";
  if (now !== null && (aborted || now !== old)) return "drop";
  return "keep";
}

/** The result of one attempt. `synced`: it went through (the state's `lastSyncedMs` moves). */
/** What a rejoin did with this device's changes: records it added one to, and records that lost one. */
export type Replayed = { applied: number; leftOut: number };
/** What a sync or join did for a server that had lost changes: how many this device put back, and how many of its own gave way to newer ones. */
export type PutBack = { putBack: number; leftOut: number };

export type Attempt = {
  status: SyncState["status"];
  synced?: boolean;
  applied?: number;
  leftOut?: number;
  /** Changes the server had lost and this device put back. */
  putBack?: number;
  /** This device's pending key settled in this attempt (see `Notice.keySettled`). */
  keySettled?: "adopted" | "dropped";
  restored?: true;
  /** What to show for the status, when the server says (see `SyncState.message`). */
  message?: string;
  /** A failure that isn't about the server (status `idle`): the worker logs it. */
  error?: ErrorBody;
};

export type SessionDeps = {
  settings: Settings;
  /** Why a sync, a join or a rejoin of this session failed with that error, as the core says. */
  whySyncFailed(x: Signed, e: ErrorBody): Promise<SyncFailure>;
  syncSession(cfg: SessionConfig): Promise<PutBack>;
  joinSession(cfg: SessionConfig, last: string | null, mode: JoinMode | null): Promise<PutBack>;
  rejoin(cfg: SessionConfig): Promise<Replayed>;
  me(server: string, token: string): Promise<Me>;
  /** Whether the server dropped this version. `again`: ask it now, however recent its last answer is. */
  tooOld(server: string, again: boolean): Promise<boolean>;
  /** Whether `server` redirects elsewhere (see {@link isMoved}). */
  isMoved(server: string): Promise<boolean>;
  /** Called once, before the first request. */
  started(): void;
};

/** A signed-in device's session: everything a session request needs. */
export type Signed = { server: string; token: string; account: AccountRecord; key: string };

/** The stored session, or null when the device has no account, no session or no key. */
export async function signedSession(s: Settings): Promise<Signed | null> {
  const [account, server, token, key] = await Promise.all([s.get("account"), s.get("server"), s.get("session"), s.get("encryptionKey")]);
  if (account === null || server === null || token === null || key === null) return null;
  return { server, token, account, key };
}

export const configOf = (x: Signed): SessionConfig => ({
  server: x.server,
  token: x.token,
  client_id: x.account.clientId,
  key: x.key,
  key_format: x.account.keyFormat,
});

/**
 * Makes a pending key this device's: the key and its client id. The pending key and
 * `lastClientId` stay until {@link finishAdopted}: a failed rejoin is retried by the next settle.
 */
export async function adoptPending(s: Settings, x: Signed, p: PendingKey): Promise<Signed> {
  const account: AccountRecord = { ...x.account, clientId: p.client_id, keyFormat: 2 };
  await s.put("encryptionKey", p.key);
  await s.put("account", account);
  return { ...x, account, key: p.key };
}

/** After the rejoin onto an adopted key's history: records the account and drops the pending key. */
export async function finishAdopted(s: Settings, x: Signed) {
  await s.put("lastClientId", x.account.clientId);
  await s.del("pendingKey");
}

/** Whether `server` moved: `GET <server>/` answers a redirect (browsers hide where to, so the page must reload). */
export async function isMoved(server: string): Promise<boolean> {
  try {
    const res = await fetch(`${server}/`, { redirect: "manual", cache: "no-store" });
    return res.type === "opaqueredirect";
  } catch {
    return false;
  }
}

/** One sync attempt of the scheduler. Never throws for the server's answers: they become statuses. */
export async function syncAttempt(deps: SessionDeps): Promise<Attempt> {
  const s = deps.settings;
  const account = await s.get("account");
  if (account === null) return { status: "local" };
  let x = await signedSession(s);
  if (x === null) return { status: "signed_out", ...((await s.get("serverRestored")) !== null && { restored: true as const }) };
  deps.started();
  let dropped = false;
  try {
    if (await deps.tooOld(x.server, false)) return { status: "update_required" };
    const pending = await s.get("pendingKey");
    if (pending !== null) {
      const me = await deps.me(x.server, x.token);
      const outcome = pendingOutcome(pending.client_id, pending.old_client_id, false, me.client_id);
      if (outcome === "keep") return { status: "rotation_unfinished" };
      if (outcome === "drop") {
        await s.del("pendingKey");
        dropped = true;
      } else {
        x = await adoptPending(s, x, pending);
        const { applied, leftOut } = await deps.rejoin(configOf(x));
        await finishAdopted(s, x);
        return { status: "idle", synced: true, keySettled: "adopted", ...(applied > 0 && { applied }), ...(leftOut > 0 && { leftOut }) };
      }
    }
    const last = await s.get("lastClientId");
    let done: PutBack;
    if (last !== x.account.clientId) {
      // An account stored without a join (signup with confirmation), or a replica of another account.
      done = await deps.joinSession(configOf(x), last, null);
      await s.put("lastClientId", x.account.clientId);
    } else done = await deps.syncSession(configOf(x));
    const { putBack, leftOut } = done;
    return { status: "idle", synced: true, ...(putBack > 0 && { putBack }), ...(leftOut > 0 && { leftOut }), ...(dropped && { keySettled: "dropped" as const }) };
  } catch (e) {
    return { ...(await failed(deps, x, e)), ...(dropped && { keySettled: "dropped" as const }) };
  }
}

/**
 * After a successful `rotate/abort` (the server runs it after any commit still in flight, so `me` is final): settles
 * this device's pending key. One whose replacement went through is adopted (`adopt`, as a sync's settle: the key,
 * then the rejoin); any other is dropped. No pending key: `cancelled`.
 */
export async function settleAborted(
  s: Settings,
  x: Signed,
  me: (server: string, token: string) => Promise<Me>,
  adopt: (x: Signed, p: PendingKey) => Promise<Replayed>,
): Promise<{ outcome: "cancelled"; dropped: boolean } | ({ outcome: "adopted" } & Replayed)> {
  const p = await s.get("pendingKey");
  if (p === null) return { outcome: "cancelled", dropped: false };
  const now = await me(x.server, x.token);
  if (pendingOutcome(p.client_id, p.old_client_id, true, now.client_id) === "adopt") return { outcome: "adopted", ...(await adopt(x, p)) };
  await s.del("pendingKey");
  return { outcome: "cancelled", dropped: true };
}

/** The status of a failed attempt. */
async function failed(deps: SessionDeps, x: Signed, e: unknown): Promise<Attempt> {
  const body = toErrorBody(e);
  // (If even the core can't be asked, what failed is all there is to say.)
  const { problem, restored, message } = await deps.whySyncFailed(x, body).catch((): SyncFailure => ({ problem: "error", restored: false, account_now: null, message: null }));
  switch (problem) {
    case "signed_out":
      if (restored) await deps.settings.put("serverRestored", true);
      await deps.settings.del("session"); // the key and the tasks stay
      return { status: problem, ...(restored && { restored }) };
    case "offline":
      return { status: (await deps.isMoved(x.server)) ? "moved" : problem };
    case "update_required":
      return { status: problem };
    default:
      // The server may have dropped this version since it was last asked.
      if (await deps.tooOld(x.server, true).catch(() => false)) return { status: "update_required" };
      if (problem === "error") return { status: problem, error: body };
      return { status: problem, ...(message !== null && { message }) };
  }
}

/** The device mode: an account means synced; otherwise `mode = "local"` means local; otherwise nothing is chosen yet. */
export async function deviceModeOf(s: Settings): Promise<DeviceMode> {
  if ((await s.get("account")) !== null) return "synced";
  return (await s.get("mode")) === "local" ? "local" : "welcome";
}

/**
 * "Use on this device only". A signed-in device is refused (sign out first). A signed-out device with an account
 * forgets it ({@link forgetAccount}): the way out when the account was deleted elsewhere, its new key is lost, or the
 * device was revoked. A pending key stays, this account's too: it may be the only copy of a replacement that went
 * through, and a later sign-in to the account picks it up. Every task stays, local only
 * (the account keeps what it had synced).
 */
export async function chooseLocalOnly(s: Settings): Promise<void> {
  if ((await s.get("account")) !== null) {
    if ((await s.get("session")) !== null) throw new Error("This device is signed in: sign out before choosing local only");
    return forgetAccount(s, false);
  }
  await s.put("mode", "local");
}

/**
 * The device keeps its tasks, local only, and forgets its account: the session, the key, the server, the account's
 * last client id. `dropPending` (the account was deleted) also drops a pending key of this account;
 * one of another account always stays (it may be the only copy of that account's new key, and a sign-in to that
 * account picks it up).
 */
export async function forgetAccount(s: Settings, dropPending: boolean): Promise<void> {
  const [account, pk] = await Promise.all([s.get("account"), s.get("pendingKey")]);
  const ours = pk !== null && account !== null && (pk.client_id === account.clientId || pk.old_client_id === account.clientId);
  if (dropPending && ours) await s.del("pendingKey");
  for (const name of ["session", "account", "server", "encryptionKey", "lastClientId"] as const) await s.del(name);
  await s.put("mode", "local");
}
