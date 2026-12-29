import type { NewPasskey } from "../core/generated/NewPasskey";
import type { PasskeyAnswer } from "../core/generated/PasskeyAnswer";
import type { PasskeyRequest } from "../core/generated/PasskeyRequest";
import type { PasskeySetup } from "../core/generated/PasskeySetup";
import { browserName } from "./deviceName";

/** How old a challenge may be to be used: the server takes it for 5 minutes. */
export const CHALLENGE_MS = 4 * 60 * 1000;

const encode = (bytes: ArrayBuffer): string =>
  btoa(Array.from(new Uint8Array(bytes), (b) => String.fromCharCode(b)).join(""))
    .replaceAll("+", "-")
    .replaceAll("/", "_")
    .replaceAll("=", "");

const decode = (text: string): Uint8Array<ArrayBuffer> => Uint8Array.from(atob(text.replaceAll("-", "+").replaceAll("_", "/")), (c) => c.charCodeAt(0));

const descriptors = (ids: string[]): PublicKeyCredentialDescriptor[] => ids.map((id) => ({ type: "public-key", id: decode(id) }));

/** Whether this browser, on this page's address, can use the passkeys of `rpId` (a server elsewhere has its own page for that). */
export const passkeysWork = (rpId: string | null | undefined): boolean =>
  rpId === location.hostname && typeof PublicKeyCredential === "function";

/** Whether it can make one here too: older browsers don't hand out the public key. */
export const canAddPasskey = (rpId: string | null | undefined): boolean => passkeysWork(rpId) && "getPublicKey" in AuthenticatorAttestationResponse.prototype;

/** What went wrong, for the person: browsers say little on purpose, and "cancelled" and "timed out" look the same. */
function failed(e: unknown, otherwise: string): Error {
  if (e instanceof DOMException && e.name === "InvalidStateError") return new Error("You already have a passkey here.");
  return new Error(otherwise);
}

/** Has the browser make a passkey. Call it straight from a click: Safari may refuse it otherwise. */
export async function createPasskey(setup: PasskeySetup): Promise<NewPasskey> {
  let made: PublicKeyCredential;
  try {
    made = (await navigator.credentials.create({
      publicKey: {
        challenge: decode(setup.challenge),
        rp: { id: setup.rp_id, name: "Velvet" },
        user: { id: decode(setup.user_id), name: setup.user_name, displayName: setup.user_name },
        pubKeyCredParams: setup.algorithms.map((alg) => ({ type: "public-key", alg })),
        excludeCredentials: descriptors(setup.exclude),
        authenticatorSelection: { residentKey: "preferred", userVerification: "preferred" },
        attestation: "none",
      },
    })) as PublicKeyCredential;
  } catch (e) {
    throw failed(e, "No passkey was added. Try again.");
  }
  const response = made.response as AuthenticatorAttestationResponse;
  const key = response.getPublicKey();
  if (key === null) throw new Error("Velvet can't use that kind of passkey.");
  return {
    name: browserName(navigator.userAgent),
    id: encode(made.rawId),
    client_data: encode(response.clientDataJSON),
    authenticator_data: encode(response.getAuthenticatorData()),
    public_key: encode(key),
  };
}

/** Has the browser answer with one of the account's passkeys; from a click, as `createPasskey`. */
export async function askPasskey(request: PasskeyRequest): Promise<PasskeyAnswer> {
  let used: PublicKeyCredential;
  try {
    used = (await navigator.credentials.get({
      publicKey: {
        challenge: decode(request.challenge),
        rpId: request.rp_id,
        allowCredentials: descriptors(request.credentials),
        userVerification: "preferred",
      },
    })) as PublicKeyCredential;
  } catch (e) {
    throw failed(e, "No passkey was used. Try again.");
  }
  const response = used.response as AuthenticatorAssertionResponse;
  return {
    id: encode(used.rawId),
    client_data: encode(response.clientDataJSON),
    authenticator_data: encode(response.authenticatorData),
    signature: encode(response.signature),
  };
}
