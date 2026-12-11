from pathlib import Path

import pytest

from erp_migrate.mapping import MigrationError, field_value, load_project


@pytest.fixture
def address_type(tmp_path: Path):
    project = tmp_path / "contacts.yml"
    project.write_text("extends: builtin:odoo-contacts\n")
    return load_project(project)["entities"]["partner"]["fields"]["type"]


@pytest.mark.parametrize("role", ["contact", "invoice", "delivery", "other", "", False, None])
def test_contact_address_role(address_type, role):
    assert field_value(address_type, {"type": role}, None) == (role or "")


@pytest.mark.parametrize("role", ["private", "custom"])
def test_unmapped_address_role_requires_explicit_handling(address_type, role):
    with pytest.raises(MigrationError, match="Unmapped selection"):
        field_value(address_type, {"type": role}, None)


@pytest.mark.parametrize("kind", ["", None, False, "supplier"])
def test_partner_kind_requires_an_explicit_source_declaration(tmp_path, kind):
    profile = tmp_path / "contacts.yml"
    profile.write_text("extends: builtin:odoo-contacts\n")
    fields = load_project(profile)["entities"]["partner"]["fields"]
    with pytest.raises(MigrationError, match="Unmapped selection"):
        field_value(fields["is_company"], {"company_type": kind}, None)
