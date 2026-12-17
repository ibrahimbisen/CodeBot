### Fixed

- Connections between your computers stay up when a Mac is busy (for example during a build). Before, macOS ran the
  part of CodeBot that holds the connections at the lowest priority, and CodeBot could close all connections when that
  part answered late.
- After a lost connection, CodeBot tries a computer that was online a short time ago at least every 15 seconds. Before,
  the wait could grow to 60 seconds.
- When the other computer is too busy to answer, the message says so. Before, it blamed a firewall, VPN or proxy.
