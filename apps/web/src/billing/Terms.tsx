import { Alert, Checkbox, FormControl, FormControlLabel, InputLabel, Link, MenuItem, Select } from "@mui/material";
import type { Plan } from "../core/generated/Plan";
import { ELSEWHERE, NOT_THERE, type Offer, SELF_HOST, WHERE, countryName } from "./text";

export const NotThere = () => (
  <>
    {NOT_THERE}
    <Link href={SELF_HOST} target="_blank" rel="noopener">
      self-host Velvet
    </Link>
    .
  </>
);

/** Whether it is sold in `country` ("": not chosen yet). */
export const isSold = (plan: Plan, country: string) => plan.countries === null || plan.countries.includes(country);

/** Where the person lives, if the plan lists countries. */
export function Country({ plan, value, onChange, disabled = false }: { plan: Plan; value: string; onChange(country: string): void; disabled?: boolean }) {
  if (plan.countries === null) return null;
  return (
    <>
      <FormControl size="small" fullWidth disabled={disabled}>
        <InputLabel id="billing-country">{WHERE}</InputLabel>
        <Select labelId="billing-country" label={WHERE} value={value} onChange={(e) => onChange(e.target.value)}>
          {plan.countries.map((c) => (
            <MenuItem key={c} value={c}>
              {countryName(c)}
            </MenuItem>
          ))}
          <MenuItem value="other">{ELSEWHERE}</MenuItem>
        </Select>
      </FormControl>
      {!isSold(plan, value) && value !== "" && (
        <Alert severity="info">
          <NotThere />
        </Alert>
      )}
    </>
  );
}

/** The sentence they tick, with the terms and the refund policy. */
export function Agree({ offer, plan, checked, onChange, disabled = false }: { offer: Offer; plan: Plan; checked: boolean; onChange(checked: boolean): void; disabled?: boolean }) {
  const link = (text: string, href: string | null) =>
    href === null ? (
      text
    ) : (
      <Link href={href} target="_blank" rel="noopener">
        {text}
      </Link>
    );
  return (
    <FormControlLabel
      control={<Checkbox checked={checked} onChange={(e) => onChange(e.target.checked)} disabled={disabled} />}
      label={
        <>
          {offer.agree}
          {link("terms", plan.terms)} and {link("refund policy", plan.refund_policy)}.
        </>
      }
    />
  );
}
