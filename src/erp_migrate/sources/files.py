import csv
from contextlib import contextmanager

from .common import SourceError, local_path


class FileSource:
    def __init__(self, config, base):
        self.entities = config.get("entities", {})
        self.base = base

    def list_entities(self):
        return sorted(self.entities)

    @contextmanager
    def _matrix(self, name):
        entry = self.entities.get(name)
        if not isinstance(entry, dict):
            raise SourceError(f"Configure a file for entity {name}")
        path = local_path(self.base, entry.get("path"))
        if path.suffix.lower() == ".csv":
            with path.open(
                encoding=entry.get("encoding", "utf-8-sig"), newline=""
            ) as src:
                yield csv.reader(
                    src, delimiter=entry.get("delimiter", ","), strict=True
                )
        elif path.suffix.lower() == ".xlsx":
            from openpyxl import load_workbook

            workbook = load_workbook(
                path, read_only=True, data_only=False, keep_links=False
            )
            try:
                sheet = (
                    workbook[entry["sheet"]] if "sheet" in entry else workbook.active
                )
                if sheet is None:
                    raise SourceError(f"No worksheet in {name}")

                def values():
                    for line in sheet.iter_rows():
                        if any(cell.data_type in {"f", "e"} for cell in line):
                            raise SourceError(
                                f"Replace formula or error cells with values in {name}"
                            )
                        yield [cell.value for cell in line]

                yield values()
            finally:
                workbook.close()
        else:
            raise SourceError(f"Use CSV or XLSX for {name}")

    @staticmethod
    def _headers(matrix, name):
        headers = list(next(matrix, ()))
        if not headers or any(not isinstance(h, str) or not h.strip() for h in headers):
            raise SourceError(f"Missing column names in {name}")
        if len(set(headers)) != len(headers):
            raise SourceError(f"Duplicate column names in {name}")
        return headers

    def discover(self, entity):
        with self._matrix(entity) as matrix:
            return {
                name: {
                    "type": "string"
                    if self.entities[entity]["path"].lower().endswith(".csv")
                    else "cell",
                    "label": name,
                }
                for name in self._headers(matrix, entity)
            }

    def rows(self, entity, fields):
        with self._matrix(entity) as matrix:
            headers = self._headers(matrix, entity)
            if missing := set(fields).difference(headers):
                raise SourceError(
                    f"Missing columns in {entity}: {', '.join(sorted(missing))}"
                )
            indices = [headers.index(name) for name in fields]
            for number, row in enumerate(matrix, start=2):
                if not row or all(x is None for x in row):
                    continue
                if len(row) != len(headers):
                    raise SourceError(
                        f"Column count differs in {entity} at row {number}"
                    )
                yield {name: row[i] for name, i in zip(fields, indices)}
