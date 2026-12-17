### Fixed

- One lost answer inside CodeBot no longer stops all connections between your computers. Before, every connection on
  this computer could stop to send, and CodeBot could close them all after a minute or two.
- When the other computer answers and then stops, the message no longer blames a firewall, VPN or proxy. It does so only
  when your network blocks the relay.

### Changed

- The log says why a connection between your computers dropped, how long it was up and how long it was away. It has no
  names, addresses or messages.
