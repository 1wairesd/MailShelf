# Bundled font licenses

MailShelf self-hosts its UI fonts (local-first: no external font requests). The
web-font binaries are bundled into the application at build time from the
[@fontsource](https://fontsource.org) npm packages. Both typefaces are licensed
under the **SIL Open Font License, Version 1.1**, which requires the license
text to accompany any redistribution of the font software — so the license files
are vendored here and shipped inside the installer via `tauri.conf.json` →
`bundle.resources`.

| Font              | Source package                   | Version | Copyright                                   | License file            |
|-------------------|----------------------------------|---------|---------------------------------------------|-------------------------|
| Inter             | `@fontsource/inter`              | 5.3.2   | Copyright 2016 The Inter Project Authors     | `OFL-Inter.txt`         |
| JetBrains Mono    | `@fontsource/jetbrains-mono`     | 5.3.1   | Copyright 2020 The JetBrains Mono Authors    | `OFL-JetBrainsMono.txt` |

Subsets bundled (see `src/main.tsx`): Latin, Latin Extended, Cyrillic and
Cyrillic Extended — the Cyrillic subsets are required because MailShelf is
Russian/CIS-facing.

- Inter project: https://github.com/rsms/inter
- JetBrains Mono project: https://github.com/JetBrains/JetBrainsMono
