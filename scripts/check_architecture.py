"""Check the dependency boundaries of the single-core protocol architecture."""
import json
import subprocess


def main():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"], text=True))
    packages = {item["name"]: item for item in metadata["packages"]}
    forbidden = {
        "passgo-protocol": {"tokio", "passgo-socket", "passgo-transport", "passgo-runtime", "passgo-adapters", "passgo-core"},
        "passgo-runtime": {"passgo-adapters", "passgo-core", "passgo-platform", "passgo-net"},
        "passgo-adapters": {"passgo-core", "passgo-platform", "passgo-net"},
        "passgo-control": {"passgo-core", "passgo-runtime", "passgo-adapters"},
        "passgo-desktop": {"passgo-core", "passgo-runtime", "passgo-adapters", "passgo-net"},
    }
    for name, denied in forbidden.items():
        deps = {item["name"] for item in packages[name]["dependencies"]
                if item["kind"] != "dev"}
        assert not deps & denied, (name, sorted(deps & denied))
    assert {"passgo-runtime", "passgo-adapters"} <= {
        item["name"] for item in packages["passgo-core"]["dependencies"]}
    print("Protocol, kernel services, runtime adapters, control and native UI boundaries verified")


if __name__ == "__main__":
    main()
