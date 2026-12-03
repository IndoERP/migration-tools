"""Project category-based Odoo units onto ERPForAll's exact relative-unit trees."""

from collections import defaultdict
from decimal import Decimal, InvalidOperation

from .mapping import MigrationError, external_id


def _id(value):
    if isinstance(value, (list, tuple)):
        value = value[0] if value else None
    if isinstance(value, bool) or not str(value).isascii() or not str(value).isdigit():
        raise MigrationError("Expected a positive source unit or category ID")
    result = int(value)
    if result <= 0:
        raise MigrationError("Expected a positive source unit or category ID")
    return result


def unit_tree(rows):
    """Return (source ID, source parent ID or None, relative factor), parents first.

    Odoo's factor_inv measures one unit in the category's reference unit.
    A category may contain synonymous 1:1 references in customized databases.
    Choose one root deterministically, preserving the others as ratio-one children.
    """
    groups = defaultdict(list)
    seen = set()
    for row in rows:
        uid, category = _id(row["id"]), _id(row["category_id"])
        if uid in seen:
            raise MigrationError("Duplicate source unit ID")
        seen.add(uid)
        kind = row["uom_type"]
        if kind not in {"reference", "smaller", "bigger"}:
            raise MigrationError("Unsupported Odoo unit type")
        try:
            factor = Decimal(str(row["factor_inv"]))
        except InvalidOperation:
            raise MigrationError("Invalid unit conversion factor") from None
        if not factor.is_finite() or factor <= 0:
            raise MigrationError("Invalid unit conversion factor")
        if kind == "reference" and factor != 1:
            raise MigrationError("A category reference must have unit factor one")
        groups[category].append((uid, kind, factor))
    result = []
    for category in sorted(groups):
        members = sorted(groups[category])
        roots = [uid for uid, kind, factor in members if kind == "reference"]
        if not roots:
            raise MigrationError("Unit category has no source reference unit")
        root = roots[0]
        result.append((root, None, Decimal(1)))
        result.extend((uid, root, factor) for uid, _, factor in members if uid != root)
    return result


class CatalogUnits:
    """Map source categories to separate target trees without assuming seed IDs."""

    UNIT_FIELDS = ("id", "name", "active", "category_id", "uom_type", "factor_inv")
    VIRTUAL = ("catalog16.root_unit", "catalog16.child_unit")
    REFERENCE = "__catalog_unit_xid"

    def __init__(self, source, source_id):
        self.source = source
        self.source_id = source_id
        self.units = None

    def __getattr__(self, attr):
        if attr in {"rows_matching", "read_binary"}:
            return getattr(self.source, attr)
        raise AttributeError(attr)

    def discover(self, entity):
        if entity in self.VIRTUAL:
            fields = self.source.discover("uom.uom")
            missing = set(self.UNIT_FIELDS) - fields.keys()
            if missing:
                raise MigrationError(f"Missing Odoo unit fields: {sorted(missing)}")
            return {
                **fields,
                "source_parent": {"type": "integer"},
                "ratio": {"type": "decimal"},
            }
        fields = self.source.discover(entity)
        if entity == "product.template" and "uom_id" in fields:
            return {**fields, self.REFERENCE: {"type": "char"}}
        return fields

    def _units(self):
        if self.units is None:
            rows = list(self.source.rows("uom.uom", list(self.UNIT_FIELDS)))
            tree = unit_tree(rows)
            by_id = {_id(row["id"]): row for row in rows}
            self.units = {
                uid: {**by_id[uid], "source_parent": parent, "ratio": str(ratio)}
                for uid, parent, ratio in tree
            }
        return self.units

    def rows(self, entity, fields):
        if entity in self.VIRTUAL:
            roots = entity == "catalog16.root_unit"
            for row in self._units().values():
                if (row["source_parent"] is None) == roots:
                    yield {key: row[key] for key in fields}
            return
        if entity != "product.template" or self.REFERENCE not in fields:
            yield from self.source.rows(entity, fields)
            return
        units = self._units()
        projected = list(
            dict.fromkeys([*(key for key in fields if key != self.REFERENCE), "uom_id"])
        )
        for row in self.source.rows(entity, projected):
            uid = _id(row["uom_id"])
            if uid not in units:
                raise MigrationError("Product references a missing source unit")
            alias = "units" if units[uid]["source_parent"] is None else "relative_units"
            xid = external_id(self.source_id, "shared", alias, [uid])
            yield {key: (xid if key == self.REFERENCE else row[key]) for key in fields}
