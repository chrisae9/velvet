import type { Metadata } from "next";
import { Article, Contact, Email } from "@/components/Article";
import { policy } from "@/policy";

export const metadata: Metadata = {
  title: "Refunds and canceling: Velvet Tasks",
  description: "How to cancel Velvet Tasks Sync, and when you get your money back.",
};

export default function Refunds() {
  return (
    <Article title="Refunds and canceling" dated>
      <h2>Canceling</h2>
      <p>
        Cancel any time in Settings under Account and devices, through Link with the email address you paid with, or by emailing <Email />. If you can&apos;t sign in, the app&apos;s
        sign-in page for subscriptions can email you a link to cancel. Sync keeps working until the end of the time you&apos;ve paid for, and you aren&apos;t charged again.
        Cancel during the {policy.trialDays}-day free trial and you pay nothing.
      </p>

      <h2>Refunds</h2>
      <ul>
        <li>
          <strong>Your first payment:</strong> ask within {policy.refundDays} days of it and we&apos;ll refund it in full, for any reason. If you had a free trial, the first payment is the one
          taken when the trial ended.
        </li>
        <li>
          <strong>Later renewals</strong> aren&apos;t refundable. You get an email before each one, so that you can cancel in time.
        </li>
        <li>
          <strong>If we shut the service down,</strong> we refund the unused part of your subscription.
        </li>
      </ul>
      <p>
        To ask, choose Get a refund next to your subscription in Settings, email <Email /> or contact Link. The money goes back to the card or account you paid with, and your subscription ends.
      </p>

      <h2>If you live in the EU or UK</h2>
      <p>
        You may have a legal right to change your mind within 14 days of buying, and again after some renewals. Our policy adds to that right and never replaces it. To use it,
        choose Get a refund next to your subscription in Settings, or on the app&apos;s sign-in page for subscriptions, or email us. You don&apos;t have to give a reason.
      </p>
      <p>Wherever you live, you keep any refund right that your local law gives you.</p>
      <Contact />
    </Article>
  );
}
