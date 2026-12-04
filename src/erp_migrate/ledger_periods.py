"""Compare period turnover and closing balances by legal company, account and currency."""

from collections import defaultdict
from dataclasses import dataclass
from datetime import date
from decimal import Decimal


@dataclass(frozen=True)
class Turnover:
    lines: int = 0
    debit: Decimal = Decimal(0)
    credit: Decimal = Decimal(0)
    foreign: Decimal = Decimal(0)

    def __post_init__(self):
        if type(self.lines) is not int or self.lines < 0:
            raise ValueError("Journal item counts must be nonnegative integers")
        if not all(isinstance(n, Decimal) and n.is_finite() for n in (self.debit, self.credit, self.foreign)):
            raise ValueError("Use finite Decimal values for ledger turnover")

    def __add__(self, other):
        return Turnover(self.lines + other.lines, self.debit + other.debit,
                        self.credit + other.credit, self.foreign + other.foreign)


def compare_periods(source, destination):
    """Accept keyed monthly aggregates, and yield controls through each active month.

    Keys are (company, YYYY-MM, account, currency). For each company period, the
    closing control carries every earlier discrepancy, including in dormant accounts.
    Foreign balances stay separate by currency. Equal and opposite amounts in two
    accounts can never cancel a discrepancy. Periods without activity on either
    side are omitted. A closing balance match alone does not verify turnover.
    """
    periods = defaultdict(list)
    for company, month, account, currency in source.keys() | destination.keys():
        if date.fromisoformat(month + "-01").isoformat()[:7] != month:
            raise ValueError("Expected a YYYY-MM ledger period")
        periods[company, month].append((account, currency))
    closing = defaultdict(dict)
    zero = Turnover()
    for company, month in sorted(periods):
        gaps = 0
        source_total = dest_total = zero
        for account, currency in periods[company, month]:
            key = company, month, account, currency
            left = source.get(key, zero)
            right = destination.get(key, zero)
            gaps += left != right
            # Only company-currency measures are additive across currencies.
            source_total += Turnover(left.lines, left.debit, left.credit)
            dest_total += Turnover(right.lines, right.debit, right.credit)
            dim = account, currency
            prior, prior_fx = closing[company].get(dim, (Decimal(0), Decimal(0)))
            balance = prior + right.debit - right.credit - left.debit + left.credit
            foreign = prior_fx + right.foreign - left.foreign
            if balance or foreign:
                closing[company][dim] = balance, foreign
            else:
                closing[company].pop(dim, None)
        yield {"company": company, "month": month, "source": source_total,
               "destination": dest_total, "turnover_differences": gaps,
               "closing_differences": len(closing[company])}
