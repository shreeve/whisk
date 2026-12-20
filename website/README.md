# Whisk website

The [site](https://shreeve.github.io/whisk/) uses the checked-in `docs/` tree. The page loads Rip, Tailwind, Inter, and artwork from relative URLs, so it works at `/` and `/whisk/`. The build leaves the technical guides and [brand assets](../docs/assets/) intact. Building and previewing are local operations.

## Edit

- [Page and installation links](app/routes/index.rip): `RELEASE` pins the Mac ZIP, release notes, and CLI build guide to the published copy release, 0.3.0. Homebrew follows the published cask. Keep the development preview separate from both installation options. Update the metadata and fallback in [index.html](../docs/index.html) with any release change.
- [Mac concept](app/components/mac-preview.rip): the dual-pane illustration uses example data and [SVG thumbnails](../docs/site/landscapes.svg). The WebP screenshots in `docs/site/` depict the copy app. Keep them separate from the sync concept.
- [CLI examples](app/components/commands.rip): check commands against the [CLI guide](../README.md). Copy supports SSH. The compare, sync, and verify examples use two local directories. Apply requires a reviewed dry-run ID and can delete destination-only files, so its template has no copy button.
- [Historical measurements](app/components/measurements.rip): check copy workloads and units against the [benchmark report](../docs/benchmarks.md). Edit appearance in [whisk.css](../docs/site/whisk.css) and initial theme selection in [index.html](../docs/index.html).

## Build and check

From the Whisk root, use Bash, Python 3, and a built [Rip](https://github.com/shreeve/rip) checkout. `RIP` defaults to the `rip` directory beside the Whisk checkout. Set it to an absolute path in a worktree.

```sh
RIP=/path/to/rip ./website/build.sh
python3 -m http.server 8000 --bind 127.0.0.1 --directory docs
```

Open the [local preview](http://127.0.0.1:8000/) and [sync anchor](http://127.0.0.1:8000/#sync). Check phone and desktop widths, keyboard focus, automatic and saved themes, and the fallback with JavaScript disabled. Toggle **Changes only** and **Checksum**, try all copy examples and benchmark tabs, and check the clipboard buttons. These controls illustrate the workflow without running commands or touching files.

Commit the Rip sources and generated `docs/site/bundle.json` together. The build also copies `rip.min.js`, `tailwind.min.js`, and the Rip license into `docs/site/`. Review any runtime changes before committing.
