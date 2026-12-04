from decimal import Decimal as D

from erp_migrate.ledger_periods import Turnover, compare_periods


def row(amount):
    return Turnover(1, D(amount), D(0), D(amount))


def test_prior_differences_survive_later_months_and_never_net_between_accounts():
    left = {(1, "2025-01", 101, 1): row("5.55"), (1, "2025-02", 102, 1): row("3.12")}
    right = {(1, "2025-01", 102, 1): row("5.55"), (1, "2025-02", 102, 1): row("3.12")}
    left[2, "2025-02", 101, 1] = right[2, "2025-02", 101, 1] = row("1")
    jan, feb, other = list(compare_periods(left, right))
    assert jan["source"] == jan["destination"]
    assert (jan["turnover_differences"], jan["closing_differences"]) == (2, 2)
    assert (feb["turnover_differences"], feb["closing_differences"]) == (0, 2)
    assert other["closing_differences"] == 0


def test_closing_recovers_only_when_the_same_account_and_currency_catch_up():
    left = {(1, "2024-11", 1, 2): row("0.25")}
    right = {(1, "2024-12", 1, 3): row("0.25"), (1, "2025-01", 1, 2): row("0.25")}
    left[1, "2025-01", 1, 3] = row("0.25")
    out = list(compare_periods(left, right))
    assert [r["closing_differences"] for r in out] == [1, 2, 0]
    assert out[-1]["turnover_differences"] == 2
