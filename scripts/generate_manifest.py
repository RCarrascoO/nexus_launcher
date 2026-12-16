#!/usr/bin/env python3
"""Generate layered manifest.json for Nexus Cross Worlds 2 (Fabric 26.1.2).

Scans the Modrinth Fabulously Optimized 26.1.2 instance + nexus_core jar,
computes SHA-1 and SHA-256 hashes, resolves permanent Modrinth CDN URLs via
Modrinth's public batch hash API (POST /v2/version_files), excludes e4mc, and
falls back to GitHub Releases URL for any custom/non-Modrinth file (e.g. nexus_core).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import urllib.request
from pathlib import Path
from urllib.parse import quote

DEFAULT_MODRINTH_PROFILE = Path.home() / ".local/share/ModrinthApp/profiles/Fabulously Optimized"
DEFAULT_NEXUS_CORE = Path("/mnt/Files/Proyectos/nexus_core/build/libs/nexus_core-0.0.6.jar")
DEFAULT_BASE_URL = "https://github.com/RCarrascoO/nexus_launcher/releases/latest/download"
MODRINTH_BATCH_API = "https://api.modrinth.com/v2/version_files"
MC_VERSION = "26.1.2"
FABRIC_LOADER = "0.20.1"

EXCLUDED_PREFIXES = (
    "e4mc",
    "waystones",
    "balm",
    "blossom",
    "cyansethome",
    # 100% server-side worldgen & mechanics (handled by the dedicated server)
    "terralith",
    "nullscape",
    "dungeons-and-taverns",
    "hopobetterunderwaterruins",
    "lithostitched",
    "clickvillagers",
    "graves",
    "polymer",
    "placeholder-api",
    "rightclickharvest",
    "jamlib",
    "sit!",
    "otterlib",
    # Unused / orphan config libraries on client
    "codxlib",
    "configmanager",
    "fzzy_config",
    "resourcefulconfig",
    # Replaced by native Punchy! compat packs/mods
    "enchantment outlines",
    "better lanterns",
)

# Client-required libraries/mods that are not installed in the local Modrinth
# profile but must ship in every profile (core layer) for nexus_core.
EXTRA_CORE_MODS = (
    {
        "filename": "smartbrainlib-fabric-26.1.2-2.0.3.jar",
        "url": "https://cdn.modrinth.com/data/PuyPazRT/versions/KwJE2YXe/smartbrainlib-fabric-26.1.2-2.0.3.jar",
        "sha256": "9fac1b22fc8e13ea843a5c15a6e11ee2e8bc9a0f703d621ad3cc4ee9fdcd9de8",
    },
    {
        "filename": "owo-lib-0.13.1+26.1.jar",
        "url": "https://cdn.modrinth.com/data/ccKDOlHs/versions/HmigD8GL/owo-lib-0.13.1%2B26.1.jar",
        "sha256": "b475b919b740e47d08f367b3056380bc4b02db414530a73c6fe62eb93c4271af",
    },
    {
        "filename": "geckolib-fabric-26.1.2-5.5.1.jar",
        "url": "https://cdn.modrinth.com/data/8BmcQJ2H/versions/gXL7ILee/geckolib-fabric-26.1.2-5.5.1.jar",
        "sha256": "63d2519dc13e302da52911727f11ecb7b6bbecc79968751a90bf607273d5f8bc",
    },
)

LOW_END_PREFIXES = (
    # Fabulously Optimized performance & fixes
    "sodium-fabric",
    "sodium-extra",
    "sodium-shadowy-path-blocks",
    "reeses-sodium-options",
    "lithium",
    "ferritecore",
    "immediatelyfast",
    "entityculling",
    "moreculling",
    "bbe-",
    "modernfix",
    "ixeris",
    "dynamic-fps",
    "fastquit",
    "rrls",
    "debugify",
    "mixintrace",
    "language-reload",
    "cwb-",
    "axolotl-item-fix",
    "controlling",
    "searchables",
    "modmenu",
    "morechathistory",
    "nochatreports",
    "crashassistant",
    "isxander-main-menu-credits",
    "shogi",
    # Cozy UI & zero-FPS-cost QoL (also satisfies Field Guide deps)
    "spatial-gui",
    "jade",
    "appleskin",
    "shulkerboxtooltip",
    "betteradvancements",
    "paginatedadvancements",
    "bettermounthud",
    "immersiveoverlays",
    "item_descriptions",
    "asphodel_api",
    "zoomify",
)

MEDIUM_PREFIXES = (
    # Punchy! native ecosystem & compat
    "punchy",
    "dont-punch-my-tacz",
    "interactivestuff",
    "enchanted_fishing_line",
    "jacaranda",
    "respackopts",
    "libjf",
    # 3rd-person animations & EMF Compat
    "entity_model_features",
    "entity_texture_features",
    "emf_compat_",
    "notenoughanimations",
    "touch_n_motion",
    "skinlayers3d",
    "elytra_physics",
    "cape-provider",
    # Camera, HUD & lightweight atmosphere
    "advancementplaques",
    "iceberg",
    "travelerstitles",
    "yungsapi",
    "continuity",
    "optigui",
    "animatica",
    "polytone",
    "puzzle",
    "cinematic_respawn",
    "controlify",
    "do_a_barrel_roll",
    "cicada-lib",
    "bettergrassify",
    "coolrain",
    "visuality",
    "skyboxify",
    "lambdynamiclights",
    "sound-physics-remastered",
    "shouldersurfing",
)

HIGH_PREFIXES = (
    # Heavy GPU/RAM/LOD tier: Distant Horizons + Iris + ComplementaryReimagined + Fabrishot
    "distanthorizons",
    "iris",
    "fabrishot",
)

LOW_END_RESOURCEPACK_KEYWORDS = (
    "immersive",
    "lowonfire",
    "fancy crops",
    "sodiumtranslations",
    "chatreportinghelper",
    "mod menu helper",
)


def file_hashes(path: Path) -> tuple[str, str]:
    h1 = hashlib.sha1()
    h256 = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h1.update(chunk)
            h256.update(chunk)
    return h1.hexdigest(), h256.hexdigest()


def lookup_modrinth_urls(sha1_list: list[str]) -> dict[str, str]:
    """Batch-lookup permanent Modrinth CDN URLs by SHA-1."""
    if not sha1_list:
        return {}
    payload = json.dumps({"hashes": sha1_list, "algorithm": "sha1"}).encode("utf-8")
    req = urllib.request.Request(
        MODRINTH_BATCH_API,
        data=payload,
        headers={
            "Content-Type": "application/json",
            "User-Agent": "NexusLauncher/0.1.0 (https://github.com/RCarrascoO/nexus_launcher)",
        },
        method="POST",
    )
    resolved: dict[str, str] = {}
    with urllib.request.urlopen(req, timeout=30) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    for sha1_key, version_obj in data.items():
        for fobj in version_obj.get("files", []):
            if fobj.get("hashes", {}).get("sha1") == sha1_key and fobj.get("url"):
                resolved[sha1_key] = fobj["url"]
                break
    return resolved


def classify_mod(filename: str) -> str | None:
    low = filename.lower()
    if any(low.startswith(p) for p in EXCLUDED_PREFIXES):
        return None
    if any(low.startswith(p) for p in HIGH_PREFIXES):
        return "high"
    if any(low.startswith(p) for p in MEDIUM_PREFIXES):
        return "medium"
    if any(low.startswith(p) for p in LOW_END_PREFIXES):
        return "low-end"
    return "core"


def classify_resourcepack(filename: str) -> str | None:
    low = filename.lower()
    if any(low.startswith(p) for p in EXCLUDED_PREFIXES):
        return None
    if any(k in low for k in LOW_END_RESOURCEPACK_KEYWORDS):
        return "low-end"
    return "medium"


def build_manifest(profile_dir: Path, nexus_core_jar: Path | None, base_url: str) -> tuple[dict, list[Path]]:
    raw_items: list[tuple[Path, str, str, str, str]] = []
    seen: set[tuple[str, str]] = set()
    base = base_url.rstrip("/")

    def collect(path: Path, layer: str, target_dir: str) -> None:
        key = (target_dir, path.name)
        if key in seen:
            return
        seen.add(key)
        s1, s256 = file_hashes(path)
        raw_items.append((path, layer, target_dir, s1, s256))

    if nexus_core_jar and nexus_core_jar.is_file():
        collect(nexus_core_jar, "core", "mods")

    mods_dir = profile_dir / "mods"
    if mods_dir.is_dir():
        for jar in sorted(mods_dir.glob("*.jar"), key=lambda p: p.name.lower()):
            layer = classify_mod(jar.name)
            if layer is not None:
                collect(jar, layer, "mods")

    shaders_dir = profile_dir / "shaderpacks"
    if shaders_dir.is_dir():
        for item in sorted(shaders_dir.iterdir(), key=lambda p: p.name.lower()):
            if item.is_file() and (item.suffix == ".zip" or item.name.endswith(".zip.txt")):
                collect(item, "high", "shaderpacks")

    rp_dir = profile_dir / "resourcepacks"
    if rp_dir.is_dir():
        for pack in sorted(rp_dir.glob("*.zip"), key=lambda p: p.name.lower()):
            rp_layer = classify_resourcepack(pack.name)
            if rp_layer is not None:
                collect(pack, rp_layer, "resourcepacks")

    modrinth_map = lookup_modrinth_urls([item[3] for item in raw_items])

    entries: list[dict] = []
    release_uploads: list[Path] = []
    for path, layer, target_dir, s1, s256 in raw_items:
        cdn_url = modrinth_map.get(s1)
        if cdn_url:
            url = cdn_url
        else:
            # GitHub Releases normalizes spaces in asset filenames to dots
            gh_asset = path.name.replace(" ", ".")
            url = f"{base}/{quote(gh_asset)}"
            release_uploads.append(path)
        entries.append(
            {
                "filename": path.name,
                "url": url,
                "sha256": s256,
                "layer": layer,
                "target_dir": target_dir,
            }
        )

    known_filenames = {entry["filename"] for entry in entries}
    for extra in EXTRA_CORE_MODS:
        if extra["filename"] in known_filenames:
            continue
        known_filenames.add(extra["filename"])
        entries.append(
            {
                "filename": extra["filename"],
                "url": extra["url"],
                "sha256": extra["sha256"],
                "layer": "core",
                "target_dir": "mods",
            }
        )

    return (
        {
            "minecraft_version": MC_VERSION,
            "fabric_loader": FABRIC_LOADER,
            "mods": entries,
        },
        release_uploads,
    )


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate Nexus Cross Worlds 2 manifest.json")
    parser.add_argument("--profile-dir", type=Path, default=DEFAULT_MODRINTH_PROFILE)
    parser.add_argument("--nexus-core", type=Path, default=DEFAULT_NEXUS_CORE)
    parser.add_argument("--base-url", type=str, default=DEFAULT_BASE_URL)
    parser.add_argument("--output", type=Path, default=Path("manifest.json"))
    parser.add_argument("--list-release-files", type=Path, default=None)
    args = parser.parse_args()

    manifest, release_uploads = build_manifest(args.profile_dir, args.nexus_core, args.base_url)
    args.output.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    counts: dict[str, int] = {"core": 0, "low-end": 0, "medium": 0, "high": 0}
    cdn_count = 0
    for m in manifest["mods"]:
        counts[m["layer"]] = counts.get(m["layer"], 0) + 1
        if "cdn.modrinth.com" in m["url"]:
            cdn_count += 1

    print(f"Generated {args.output} ({len(manifest['mods'])} entries): {counts}")
    print(f"  Modrinth CDN resolved: {cdn_count}/{len(manifest['mods'])}")
    print(f"  Need GitHub Release upload ({len(release_uploads)}):")
    for p in release_uploads:
        print(f"    - {p}")
    if args.list_release_files:
        args.list_release_files.write_text("\n".join(str(p) for p in release_uploads) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
