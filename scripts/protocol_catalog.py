"""Read the Rust registry for source-tree acceptance tools, including pre-build checks."""
from pathlib import Path
import re


def registry_keys():
    source = Path(__file__).resolve().parents[1] / 'crates/protocol/src/registry.rs'
    catalog = source.read_text(encoding='utf-8').split('pub const DESCRIPTORS:', 1)[1]
    declaration, entries = catalog.split('= [', 1)
    count = int(declaration.split(';')[1].split(']')[0])
    keys = re.findall(r'\bkey:\s*"([a-z][a-z0-9_-]*)"', entries.split('];', 1)[0])
    if not keys or len(keys) != count or len(set(keys)) != count:
        raise ValueError('Protocol descriptors must have unique canonical keys')
    return tuple(keys)


PROTOCOLS = registry_keys()
