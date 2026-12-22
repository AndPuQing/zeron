import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { creditRate, isDayKey, NO_CUTOVER } from "../../src/cloud/metering";
import { CREDIT_PACK, PLANS } from "../../src/cloud/stripe";

const BILLABLE_SECONDS_PER_DOLLAR = 100_000;

const wrangler = readFileSync(new URL("../../wrangler.jsonc", import.meta.url), "utf8");
const secondsPerCredit = 30;

const dollars = (credits: number, secondsPerCredit: number) =>
  (credits * secondsPerCredit) / BILLABLE_SECONDS_PER_DOLLAR;

describe("credit pricing", () => {
  it("keeps hosted billing disabled in the self-hosted Worker", () => {
    expect(wrangler).not.toMatch(/^\s*"CLOUD_CREDIT_(SECONDS|RATE_FROM)"\s*:/m);
  });

  it.each(PLANS.map((plan) => [plan.name, plan] as const))("%s costs less at full use than its price", (_name, plan) => {
    expect(dollars(plan.monthlyCredits, secondsPerCredit)).toBeLessThan(plan.priceCents / 100);
  });

  it("a credit pack costs less than its price", () => {
    expect(dollars(CREDIT_PACK.credits, secondsPerCredit)).toBeLessThan(CREDIT_PACK.priceCents / 100);
  });

  it("does not change the rate for an unset cutover", () => {
    const from = "SET-AT-DEPLOY";
    expect(isDayKey(from)).toBe(false);
    expect(creditRate(String(secondsPerCredit), from)).toEqual(NO_CUTOVER);
  });
});
