"""Reviewed Indonesian contract settings for the native payroll localization."""

from datetime import date
from decimal import Decimal, InvalidOperation

from .mapping import MigrationError

FLAGS = {"id_jkn", "id_jht", "id_jp", "id_jkm", "id_jkp"}
MONEY = {"id_minimum_wage", "id_fixed_allowance"}
DATES = {"id_service_start", "id_pkwt_start", "id_employment_end"}
IDENTIFIERS = {"id_payroll_tin", "id_payroll_kpj", "id_payroll_jkn_number"}
SELECTION = {
    "id_tax_recipient": {"employee", "monthly_temp", "daily", "professional"},
    "id_ptkp": {
        f"{status}/{children}" for status in ("TK", "K") for children in range(4)
    },
    "id_jkk_risk": {"none", "very_low", "low", "medium", "high", "very_high"},
}
FIELDS = FLAGS | MONEY | DATES | IDENTIFIERS | SELECTION.keys()


def money(value):
    try:
        amount = Decimal(str(value))
        if amount.is_finite() and amount >= 0:
            return amount
    except InvalidOperation:
        pass
    raise MigrationError("Indonesian contract amounts must be finite and nonnegative")


def indonesia_contract(row, decisions):
    if not isinstance(decisions, dict) or decisions.keys() != FIELDS:
        raise MigrationError(
            "A reviewed value is required for each Indonesian contract setting"
        )
    out = {}
    for field, value in decisions.items():
        if isinstance(value, dict):
            if set(value) == {"source"} and isinstance(value["source"], str):
                key = value["source"]
                if key not in row:
                    raise MigrationError(f"{field}: source contract field is absent")
                value = row[key]
            elif set(value) == {"sum"} and field in MONEY:
                keys = value["sum"]
                if (
                    not isinstance(keys, list)
                    or not keys
                    or not all(isinstance(k, str) and k in row for k in keys)
                    or len(keys) != len(set(keys))
                ):
                    raise MigrationError(
                        f"{field}: summed source fields must be present and distinct"
                    )
                value = sum(money(row[k]) for k in keys)
            else:
                raise MigrationError(f"{field}: invalid source mapping")
        if field in FLAGS and type(value) is not bool:
            raise MigrationError(f"{field}: explicit boolean enrollment required")
        if field in SELECTION and (
            not isinstance(value, str) or value not in SELECTION[field]
        ):
            raise MigrationError(f"{field}: invalid Indonesian contract selection")
        if field in MONEY:
            value = format(money(value), "f")
        if field in DATES or field in IDENTIFIERS:
            if value is False or value is None:
                value = ""
            if not isinstance(value, str):
                raise MigrationError(
                    f"{field}: supply an ISO date or a text identifier"
                )
        if field in DATES and value:
            try:
                value = date.fromisoformat(value).isoformat()
            except ValueError as exc:
                raise MigrationError(f"{field}: invalid ISO date") from exc
        out[field] = value
    return out
