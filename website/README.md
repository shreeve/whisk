# Whisk website

[GitHub Pages](https://shreeve.github.io/whisk/) serves `docs/` from `main`. The technical notes and benchmarks live there too. **A push to `main` deploys the site.** The page describes 0.4.0, so push it together with the approved release. Keep the download, Homebrew, and setup instructions aligned with that release.

Edit [the Rip page](app/routes/index.rip), [components](app/components/ui.rip), [styles](../docs/site/whisk.css), and [HTML shell](../docs/index.html). Run `./website/build.sh` from the repository root to package the Rip modules and copy the Rip and Tailwind runtimes. The build needs Python 3 and a built [Rip](https://github.com/shreeve/rip) checkout with `LICENSE`, `dist/@rip/rip.min.js`, and `dist/@rip/tailwind.min.js`. Set `RIP=/absolute/path/to/rip` unless the checkout sits beside this one. Commit the sources and generated files together.

To preview the tracked bundle, run `python3 -m http.server 8000 --bind 127.0.0.1 --directory docs` from the root. After deployment, check the project URL, direct section links, both themes, screenshot enlargement, and the copy buttons.

## Screenshots

Build the app with `macos/Scripts/build-app.sh`, then run `python3 -B website/capture.py`. It creates synthetic folders at `/Users/Shared/Studio` and `/Users/Shared/Archive`, renders the app’s own views in both themes at 2×, writes lossless WebP files to `docs/site/`, and removes the folders. It stops if either folder already exists. Pass another directory to compare a new set before replacing the tracked one. Check the counts in the page text against the preview it prints.

The [layout guide](../docs/app-design.md), [README](../README.md), and site share these files. Rebuild the [social card](social.html) after changing the browser screenshot. Match performance numbers to the [app benchmarks](../docs/pairsync-benchmarks.md) and [engine benchmarks](../docs/benchmarks.md).
