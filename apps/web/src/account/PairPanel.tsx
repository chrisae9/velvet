import { useEffect, useState } from "react";
import { Alert, Box, Button, TextField, Typography } from "@mui/material";
import QRCode from "qrcode";
import { useEngine } from "../state/EngineProvider";
import type { LinkState } from "../core/generated/LinkState";
import { LINK_POLL_MS } from "../engine/rpc";
import { LINK, expiresInText, pairLeftMs } from "./devices";
import { errorText } from "../lib/errorText";
import { CopyButton } from "./CopyButton";

/**
 * Set up another device: "Show a setup code" shows it as a QR and as text with Copy and a countdown (10 minutes). Once
 * the new device has used it, this asks for the number that one shows; only then is it linked. The code is dropped on
 * Hide, on expiry and when the dialog closes (this unmounts), and nothing can be linked with it then. `onHidden` runs
 * when a shown code goes away, for the device list to refresh. `disabled`: no code can be made now (such as before the
 * email is confirmed).
 */
export function PairPanel({ onHidden, disabled = false }: { onHidden(): void; disabled?: boolean }) {
  const engine = useEngine();
  const [shown, setShown] = useState<{ code: string; receivedMs: number; qr: string | null } | null>(null);
  const [busy, setBusy] = useState(false);
  const [link, setLink] = useState<LinkState>({ state: "open" });
  const [said, setSaid] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [now, setNow] = useState(() => Date.now());

  const show = async () => {
    if (!engine) return;
    setBusy(true);
    setError(null);
    setSaid(null);
    setLink({ state: "open" });
    try {
      const r = await engine.call<{ code: string }>({ op: "pairCode" });
      const received = Date.now();
      setNow(received);
      setShown({ code: r.code, receivedMs: received, qr: null });
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const code = shown?.code ?? null;
  useEffect(() => {
    if (code === null) return;
    let stale = false;
    QRCode.toDataURL(code, { margin: 2, width: 220, errorCorrectionLevel: "M" }).then(
      (qr) => {
        if (!stale) setShown((s) => (s !== null && s.code === code ? { ...s, qr } : s));
      },
      // No QR (it can't fail for a code this short); the text is still there. Nothing is logged: it holds the code.
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [code]);

  const linking = link.state === "linking";
  // The countdown, on this page's clock from when the code arrived (never the server's clock against the page's); at
  // expiry the code goes.
  const receivedMs = shown?.receivedMs ?? null;
  useEffect(() => {
    if (receivedMs === null || linking) return;
    const t = setInterval(() => {
      const n = Date.now();
      setNow(n);
      if (pairLeftMs(receivedMs, n) === 0) {
        setShown(null);
        setSaid(LINK.expired);
        onHidden();
      }
    }, 1000);
    return () => clearInterval(t);
  }, [receivedMs, linking, onHidden]);
  const left = receivedMs === null ? null : expiresInText(pairLeftMs(receivedMs, now));

  // How far the new device got. When the code goes, nothing can be linked with it any more (once a number was chosen,
  // the server goes on).
  useEffect(() => {
    if (code === null || !engine) return;
    let gone = false;
    let over = false;
    let timer: ReturnType<typeof setTimeout>;
    const end = () => {
      over = true;
      setShown(null);
      onHidden();
    };
    const again = () => {
      timer = setTimeout(
        () =>
          void engine.call<LinkState>({ op: "pairPoll", code }).then(
            (next) => {
              if (gone) return;
              setLink(next);
              if (next.state === "linked") {
                setSaid(LINK.linked);
                end();
              } else again();
            },
            (e: unknown) => {
              if (gone) return;
              setError(errorText(e));
              end();
            },
          ),
        LINK_POLL_MS,
      );
    };
    again();
    return () => {
      gone = true;
      clearTimeout(timer);
      if (!over) engine.call({ op: "pairDeny", code }).catch(() => {});
    };
  }, [code, engine, onHidden]);

  const choose = async (number: number) => {
    if (!engine || code === null) return;
    setBusy(true);
    try {
      await engine.call({ op: "pairChoose", code, number });
      setLink({ state: "linking" });
    } catch (e) {
      setError(errorText(e));
      setShown(null);
      onHidden();
    } finally {
      setBusy(false);
    }
  };

  const hide = () => {
    setShown(null);
    onHidden();
  };

  if (shown === null || left === null) {
    return (
      <Box sx={{ display: "flex", flexDirection: "column", gap: 1, alignItems: "flex-start" }}>
        <Typography variant="body2" color="text.secondary">
          {LINK.intro}
        </Typography>
        {said !== null && <Typography role="status">{said}</Typography>}
        <Button variant="outlined" disabled={!engine || busy || disabled} onClick={() => void show()}>
          Show a setup code
        </Button>
        {error && <Alert severity="error">{error}</Alert>}
      </Box>
    );
  }

  if (linking) return <Typography role="status">{LINK.linking}</Typography>;

  if (link.state === "asks")
    return (
      <Box role="group" aria-labelledby="link-title" sx={{ display: "flex", flexDirection: "column", gap: 1.5 }}>
        <Typography id="link-title" variant="subtitle1" role="status">
          {LINK.title}
        </Typography>
        <Typography sx={{ overflowWrap: "anywhere" }}>{LINK.asks(link.device_name)}</Typography>
        <Typography>{LINK.choose}</Typography>
        <Box sx={{ display: "flex", gap: 1 }}>
          {link.numbers.map((n) => (
            <Button key={n} variant="outlined" size="large" disabled={busy} onClick={() => void choose(n)} sx={{ flex: 1, fontSize: 22 }}>
              {n}
            </Button>
          ))}
        </Box>
        <Button disabled={busy} onClick={hide} sx={{ alignSelf: "flex-end" }}>
          {LINK.deny}
        </Button>
      </Box>
    );

  return (
    <Box sx={{ display: "flex", flexDirection: "column", gap: 1.5 }}>
      <Typography>{LINK.scan}</Typography>
      {shown.qr !== null && <Box component="img" src={shown.qr} alt="QR code of the setup code" sx={{ width: 220, height: 220, alignSelf: "center", bgcolor: "#fff" }} />}
      <Box sx={{ display: "flex", gap: 1, alignItems: "flex-start" }}>
        <TextField
          label="Setup code"
          value={shown.code}
          multiline
          fullWidth
          size="small"
          slotProps={{ htmlInput: { readOnly: true, spellCheck: false }, input: { sx: { fontFamily: "monospace", fontSize: 12, overflowWrap: "anywhere" } } }}
          onFocus={(e) => e.target.select()}
        />
        <CopyButton text={shown.code} />
      </Box>
      <Box sx={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 1 }}>
        <Typography variant="body2" color="text.secondary">
          {left}
        </Typography>
        <Button onClick={hide}>Hide</Button>
      </Box>
    </Box>
  );
}
