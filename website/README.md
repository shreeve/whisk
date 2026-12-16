# Whisk on GitHub Pages

[The website](https://shreeve.github.io/whisk/) runs from the `docs/` directory on `main`. GitHub Pages serves the checked-in files. No build step runs on the visitor’s machine beyond loading the Rip and Tailwind browser runtimes.

- Edit the page in [app/routes/index.rip](app/routes/index.rip) and the examples in [app/components](app/components). Check command semantics against the [CLI guide](../README.md) and chart values against [the benchmark report](../docs/benchmarks.md).
- Edit metadata and first-paint theme selection in [docs/index.html](../docs/index.html). Styles, Inter, artwork, and runtime files are in [docs/site](../docs/site/). Keep asset references relative for project hosting.
- Run `./website/build.sh` after editing Rip. It bundles the sources into `docs/site/bundle.json` and copies the browser runtimes from a built [Rip](https://github.com/shreeve/rip) checkout. Set `RIP` to its path to override the default. Python 3 and Bash are required.
- From the repository root run `python3 -m http.server 8000 --bind 127.0.0.1 --directory docs`. Open [the preview](http://127.0.0.1:8000/). Check automatic and manual themes, copy buttons, layout examples, benchmarks, and in-page links on desktop and mobile. Commit both source and generated files.

The landing page shares the documentation root with the technical guides and [brand assets](../docs/assets/). The build leaves those files intact.
