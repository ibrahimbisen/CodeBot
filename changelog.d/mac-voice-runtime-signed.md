### Fixed

- Local voice works again in the Mac app: the composer mic, voice mode and spoken replies use the local models on this Mac. The app did not sign its voice libraries, so macOS refused to load them and the mic showed "Run `bun run voice:prepare`". That message now tells you to update or reinstall CodeBot.
