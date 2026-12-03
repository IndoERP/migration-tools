import json
from decimal import Decimal

import pytest

from erp_migrate.business_stock import validate_catalog
from erp_migrate.legacy_units import CatalogUnits, unit_tree
from erp_migrate.mapping import MigrationError, external_id


def unit(uid, category, kind, ratio, name="Units", active=True):
    return {
        "id": uid,
        "category_id": [category, "Dimension"],
        "uom_type": kind,
        "factor_inv": ratio,
        "name": name,
        "active": active,
    }


def test_unit_tree_preserves_dimensions_and_inactive_ratio():
    units = [
        unit(4, 9, "smaller", "0.125", active=False),
        unit(1, 4, "reference", "1"),
        unit(8, 9, "reference", "1"),
        unit(2, 4, "bigger", "12"),
        unit(5, 9, "reference", "1"),
    ]
    expected = [
        (1, None, 1),
        (2, 1, 12),
        (5, None, 1),
        (4, 5, Decimal(".125")),
        (8, 5, 1),
    ]
    assert unit_tree(units) == unit_tree(reversed(units)) == expected


@pytest.mark.parametrize(
    "units",
    [
        [unit(1, 1, "bigger", "12")],
        [unit(1, 1, "reference", "1"), unit(1, 1, "smaller", "0.5")],
        [unit(1, 1, "reference", "0.1")],
        [unit(1, 1, "reference", 1), unit(2, 1, "smaller", "NaN")],
    ],
)
def test_invalid_tree_is_rejected(units):
    with pytest.raises(MigrationError):
        unit_tree(units)


class Adapter:
    def __init__(self):
        self.data = {
            "uom.uom": [unit(3, 9, "reference", 1), unit(4, 9, "smaller", ".125")],
            "product.template": [{"id": 8, "uom_id": [4, "Hours"]}],
        }

    def discover(self, entity):
        return {k: {"type": "value"} for k in self.data[entity][0]}

    def rows(self, entity, fields):
        for record in self.data[entity]:
            yield {k: record[k] for k in fields}


def test_catalog_uses_derived_unit_external_id():
    data = CatalogUnits(Adapter(), "example")
    assert "source_parent" in data.discover("catalog16.child_unit")
    assert list(data.rows("catalog16.root_unit", ["id"])) == [{"id": 3}]
    assert list(
        data.rows("catalog16.child_unit", ["id", "source_parent", "ratio"])
    ) == [{"id": 4, "source_parent": 3, "ratio": "0.125"}]
    assert list(data.rows("product.template", ["id", data.REFERENCE])) == [
        {
            "id": 8,
            data.REFERENCE: external_id("example", "shared", "relative_units", [4]),
        }
    ]


class Evidence:
    def __init__(self, visible, variants):
        self.visible, self.variants = visible, variants

    def batches(self, company, alias, size):
        if alias == "coverage":
            yield [
                {
                    "source_key": '["12"]',
                    "payload": json.dumps({"variants": self.visible}),
                }
            ]
        else:
            yield [
                {"payload": json.dumps({"template": [parent, "A"], "active": active})}
                for parent, active in self.variants
            ]


def test_archived_single_child_from_inverse_link():
    validate_catalog(Evidence(0, [(12, False)]), 1, "coverage", "variants")
    validate_catalog(Evidence(1, [(12, True)]), 1, "coverage", "variants")


@pytest.mark.parametrize(
    ("visible", "children"),
    [
        (0, []),
        (1, []),
        (0, [(12, True)]),
        (1, [(12, True), (12, False)]),
        (2, [(12, False)]),
        (1, [(12, True), (99, True)]),
    ],
)
def test_missing_multiple_and_unowned_children_fail(visible, children):
    with pytest.raises(MigrationError):
        validate_catalog(Evidence(visible, children), 1, "coverage", "variants")


def test_reconcile_generated_variant_idempotently_and_detect_drift(tmp_path):
    from erp_migrate.business_stock import _reconcile_variants
    from erp_migrate.state import State

    class Target:
        def __init__(self):
            self.child = {
                "id": 90,
                "product_tmpl_id": 45,
                "default_code": "Part",
                "barcode": False,
                "active": True,
            }
            self.writes = 0

        def ids(self, company, model, names):
            return dict.fromkeys(names, 45)

        def call(self, company, model, method, body, key=None):
            if method == "search_read":
                return [self.child.copy()]
            assert method == "write" and key and body["ids"] == [90]
            self.writes += 1
            self.child.update(body["vals"])

        def records(self, company, model, ids, fields):
            return {90: self.child.copy()}

    state = State(tmp_path / "checkpoint", "test")
    try:
        state.stage(1, "catalog", "test.parent", ["6"], {}, "parent")
        state.stage(
            1,
            "variants",
            "test.child",
            ["12"],
            {"template": [6, "Part"], "active": False, "sku": "Part", "barcode": False},
            "child",
        )
        target = Target()

        def replay(operation):
            _reconcile_variants(operation, state, target, 1, "variants", "catalog")

        replay("dry-run")
        assert target.writes == 0
        replay("apply")
        replay("resume")
        replay("reconcile")
        assert target.writes == 1
        assert state.previous(1, "test.child")["target_id"] == 90
        target.child["active"] = True
        with pytest.raises(MigrationError, match="activation differs"):
            replay("resume")
        target.child.update(active=False, default_code="Edited")
        with pytest.raises(MigrationError, match="SKU or barcode differs"):
            replay("reconcile")
    finally:
        state.close()
