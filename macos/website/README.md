# PairSync website

[GitHub Pages](https://shreeve.github.io/pairsync/) serves lowercase `docs/` from `main`. The technical notes and benchmarks live there too. Build only the site files.

Keep download and setup instructions aligned with the [published release](https://github.com/shreeve/pairsync/releases/latest). The Whisk FAQ distinguishes the public installer from development builds. A push to `main` can deploy the site before the app is released.

Edit [the Rip page](app/routes/index.rip), [components](app/components/ui.rip), [styles](../docs/site/pairsync.css), and [HTML shell](../docs/index.html). Run `./website/build.sh` from the repository root to package the Rip modules and copy the Rip and Tailwind runtimes. The build needs Python 3 and a built [Rip](https://github.com/shreeve/rip) checkout with `LICENSE`, `dist/@rip/rip.min.js`, and `dist/@rip/tailwind.min.js`. It defaults to `../rip` relative to the PairSync root. To use a different checkout, run `RIP=/absolute/path/to/rip ./website/build.sh`. Commit the sources and generated files together.

For a local preview of the tracked bundle, no Rip checkout is needed. From the root, serve `docs/` with `python3 -m http.server 8000 --bind 127.0.0.1 --directory docs`. Verify the project URL after deployment, including direct section links, both themes, screenshot enlargement, and the Homebrew copy button.

The [screenshots](../docs/design/IMPLEMENTATION.md) and README use the same lossless WebP assets. Keep the captures paired by theme. Use synthetic data, check the changed and deleted counts against the native preview, and keep the original 2× aspect ratios. Match performance numbers to the [two-Mac report](../docs/whisk-benchmark.md).
