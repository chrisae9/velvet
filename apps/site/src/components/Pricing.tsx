"use client";
import type { ReactNode } from "react";
import { Box, Button, Container, Link, Stack, Typography } from "@mui/material";
import Check from "@mui/icons-material/Check";
import { links } from "@/links";
import { onSale, policy } from "@/policy";
import { sectionTitle } from "./Sections";

const small = { fontSize: 14, color: "text.secondary", lineHeight: 1.6 } as const;

function Plan({ name, price, also, points, children }: { name: string; price: ReactNode; also: string; points: string[]; children: ReactNode }) {
  return (
    <Box sx={{ p: { xs: 3, md: 4 }, borderRadius: 2, bgcolor: "custom.card", border: 1, borderColor: "divider", display: "flex", flexDirection: "column" }}>
      <Typography component="h3" sx={{ fontSize: 19, fontWeight: 500 }}>
        {name}
      </Typography>
      <Typography sx={{ mt: 1.5, fontSize: 36, fontWeight: 500, lineHeight: 1.2 }}>{price}</Typography>
      <Typography sx={{ mt: 0.5, color: "text.secondary" }}>{also}</Typography>
      <Stack component="ul" spacing={1} sx={{ listStyle: "none", m: 0, mt: 3, mb: 3, p: 0 }}>
        {points.map((p) => (
          <Box component="li" key={p} sx={{ display: "flex", gap: 1.25, alignItems: "flex-start" }}>
            <Check aria-hidden sx={{ color: "primary.main", fontSize: 20, mt: "2px" }} />
            <Typography>{p}</Typography>
          </Box>
        ))}
      </Stack>
      <Box sx={{ mt: "auto" }}>{children}</Box>
    </Box>
  );
}

const button = { py: 1.25, borderRadius: 999, fontSize: 16, boxShadow: "none" } as const;

export function Pricing() {
  return (
    <Box component="section" id="pricing" aria-labelledby="pricing-title" sx={{ py: { xs: 8, md: 12 }, scrollMarginTop: 48 }}>
      <Container maxWidth="md">
        <Typography id="pricing-title" component="h2" sx={{ ...sectionTitle, textAlign: "center" }}>
          Pricing
        </Typography>
        <Typography sx={{ mt: 2, textAlign: "center", fontSize: 18, color: "text.secondary", lineHeight: 1.6 }}>
          Velvet is free on one device, with no account. To sync your devices, pick one:
        </Typography>
        <Box sx={{ mt: { xs: 4, md: 6 }, display: "grid", gap: 2.5, gridTemplateColumns: { xs: "1fr", sm: "1fr 1fr" } }}>
          <Plan
            name="Velvet Tasks Sync"
            price={
              <>
                {policy.priceMonth}{" "}
                <Box component="span" sx={{ fontSize: 18, fontWeight: 400, color: "text.secondary" }}>
                  a month
                </Box>
              </>
            }
            also={`or ${policy.priceYear} a year, plus tax`}
            points={[`Free for ${policy.trialDays} days`, "We run the server", "Cancel any time"]}
          >
            {onSale ? (
              <Button variant="contained" size="large" fullWidth href={links.subscribe} sx={button}>
                Try it free
              </Button>
            ) : (
              <Button variant="contained" size="large" fullWidth disabled sx={button}>
                Coming soon
              </Button>
            )}
            <Typography sx={{ ...small, mt: 2 }}>
              Card required. You pay nothing until the trial ends; then it renews until you cancel. US only for now.
            </Typography>
          </Plan>
          <Plan name="Self-hosted" price="Free" also="on your own server" points={["The same apps and encryption", "You run the server", "Open source"]}>
            <Button variant="outlined" size="large" fullWidth href={links.selfHost} sx={button}>
              Read the guide
            </Button>
          </Plan>
        </Box>
        <Typography sx={{ ...small, mt: 3, textAlign: "center" }}>
          Have an account? <Link href={links.app}>Sign in</Link> or <Link href={links.subscribe}>manage your subscription</Link>.
        </Typography>
      </Container>
    </Box>
  );
}
