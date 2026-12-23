"""The nodes of a figcraft-cli JSON export, for every script that reads one."""


def flatten_nodes(document):
    """Give every node the flat legacy shape, whichever figcraft-cli exported it.

    figcraft-cli 0.20.0 nests the type and its payload under `kind`, writes the
    children of an instance as mirrors that keep only their overrides next to a
    `source` reference, and moves a resized copy's path into the shared `vectors`
    list; earlier versions wrote every field on the node itself.
    """
    raw = {int(key): node for key, node in document["nodes"].items()}
    vectors = document.get("vectors", [])
    flat = {}

    def resolve(key):
        if key in flat:
            return flat[key]
        node = raw[key]
        merged = {}
        if node.get("mirror") and node.get("source") in raw:
            inherited = resolve(node["source"])
            merged.update(
                (field, value)
                for field, value in inherited.items()
                if field not in ("id", "parent")
            )
        kind = node.get("kind")
        if isinstance(kind, dict):
            merged.update(kind)
        merged.update(
            (field, value) for field, value in node.items() if field != "kind"
        )
        reference = node.get("vectorRef")
        if (
            "network" not in node
            and isinstance(reference, int)
            and 0 <= reference < len(vectors)
        ):
            merged["network"] = vectors[reference]
        flat[key] = merged
        return merged

    for key in raw:
        resolve(key)
    return flat
