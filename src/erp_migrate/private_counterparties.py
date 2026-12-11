"""Restore an anonymised counterparty FK from a sealed source crosswalk."""

import re
from uuid import NAMESPACE_URL, uuid5

from .mapping import MigrationError


def restore_private_counterparty(target, company, external_id, *, create=False):
    """Read back the native archived identity, optionally creating it on first delivery.

    The caller retains the original party and its token in its private source archive.
    Do not pass personal fields or publish a reversible source key in the external ID.
    """
    if (
        type(company) is not int
        or company <= 0
        or not re.fullmatch(r"__import__\.archived_party_[0-9a-f]{32}", external_id)
    ):
        raise MigrationError(
            "Expected a company and an opaque archived-party external ID"
        )
    model = "res.partner"
    meta = target.call(company, model, "fields_get", {"attributes": ["selection"]})
    if not any(
        key == "archived_private"
        for key, _ in meta.get("type", {}).get("selection", [])
    ):
        raise MigrationError("Target lacks native private archived counterparties")
    expected = {
        "name": "Private archived party",
        "type": "archived_private",
        "active": False,
        "company_id": company,
    }
    assigned = target.ids(company, model, [external_id])
    if not assigned:
        if not create:
            return None
        created, _ = target.load(
            company,
            model,
            ["name", "type", "active", "company_id/.id"],
            [[external_id, expected["name"], expected["type"], "False", str(company)]],
            uuid5(NAMESPACE_URL, f"archived-party:{company}:{external_id}"),
        )
        assigned = target.ids(company, model, [external_id])
        if len(created) != 1 or assigned != {external_id: created[0]}:
            raise MigrationError("Restored archived party has a different identity")
    tid = assigned[external_id]
    withheld = [
        "parent_id",
        "ref",
        "email",
        "phone",
        "vat",
        "street",
        "street2",
        "city",
        "zip",
        "website",
        "user_ids",
    ]
    row = target.records(company, model, [tid], [*expected, *withheld])[tid]
    if any(row[k] != value for k, value in expected.items()) or any(
        row[k] for k in withheld
    ):
        raise MigrationError(
            "Existing target identity is not the expected anonymised archived party"
        )
    return tid
