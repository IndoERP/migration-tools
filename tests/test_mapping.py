import zipfile

import pytest

from erp_migrate.mapping import (
    MigrationError,
    external_id,
    field_value,
    load_project,
    ordered,
)


def test_duplicate_yaml_and_inheritance(tmp_path):
    parent = tmp_path / "parent.yml"
    parent.write_text("entities: {p: {fields: {name: label}}}\n")
    path = tmp_path / "p.yml"
    path.write_text("extends: parent.yml\nentities: {p: {key: id}}\n")
    assert load_project(path)["entities"]["p"] == {
        "fields": {"name": "label"},
        "key": "id",
    }
    parent.write_text("name: a\nname: b\n")
    with pytest.raises(MigrationError, match="Duplicate YAML"):
        load_project(path)
    parent.write_text("extends: p.yml\n")
    with pytest.raises(MigrationError, match="cycle"):
        load_project(path)


def test_stable_id_component_boundaries_and_cycle():
    assert external_id("a", "b", "name", ["c", "d"]) != external_id(
        "a", "b", "name", ["c,d"]
    )
    with pytest.raises(MigrationError, match="Cyclic"):
        ordered({"a": {"depends_on": ["b"]}, "b": {"depends_on": ["a"]}})


def test_scalar_inputs():
    assert (
        field_value({"source": "x", "transform": "decimal"}, {"x": "12.500"}, None)
        == "12.500"
    )
    with pytest.raises(MigrationError, match="Invalid decimal"):
        field_value({"source": "x", "transform": "decimal"}, {"x": "NaN"}, None)
    with pytest.raises(MigrationError, match="Unmapped selection"):
        field_value({"source": "x", "map": {"a": "b"}}, {"x": "secret"}, None)


def test_zip_profiles_inherit_and_detect_cycles(tmp_path, monkeypatch):
    package = tmp_path / "app.zip"
    with zipfile.ZipFile(package, "w") as z:
        z.writestr("profiles/base.yaml", "version: 1")
        z.writestr("profiles/addon.yaml", "extends: builtin:base")
        z.writestr("profiles/cycle.yaml", "extends: builtin:cycle")
    project = tmp_path / "project.yaml"
    with zipfile.ZipFile(package) as z:
        monkeypatch.setattr("erp_migrate.mapping.files", lambda _: zipfile.Path(z))
        project.write_text("extends: builtin:addon")
        assert load_project(project) == {"version": 1}
        project.write_text("extends: builtin:cycle")
        with pytest.raises(MigrationError, match="inheritance cycle"):
            load_project(project)
