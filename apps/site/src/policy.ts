// The numbers and addresses that the policy pages promise, in one place.
//
// The sync server has its own settings for the same things (STRIPE_TRIAL_DAYS, REFUND_DAYS,
// LAPSE_SYNC_OFF_DAYS, LAPSE_DELETE_DAYS, YEARLY_REMINDER_DAYS, SUPPORT_EMAIL; see deploy/server/README.md) and its own sentences (crates/velvet-server/src/billing/text.rs). Change both together.

/** Whether everyone can subscribe. Until then the site says "Coming soon", and the policy pages say so too. */
export const onSale: boolean = false;

export const description = `A simple to-do app for your phone and browser that works with Taskwarrior. End-to-end encrypted sync${onSale ? ": use ours, or run your own server" : ". Self-hosted in minutes"}. Open source.`;

export const policy = {
  contactEmail: "contact@porple.software",
  priceMonth: "$2.99",
  priceYear: "$29.99",
  trialDays: 14,
  /** After the first payment. */
  refundDays: 14,
  /** Counted from the end of a subscription. */
  syncOffAfterDays: 30,
  tasksDeletedAfterDays: 90,
  yearlyReminder: "30 to 45 days",
  priceChangeNoticeDays: 30,
  termsChangeNoticeDays: 30,
  shutdownNoticeDays: 60,
} as const;
