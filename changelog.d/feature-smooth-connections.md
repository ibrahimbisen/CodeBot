### Fixed

- A connection to another server stays up on weak or changing internet, for example hotel Wi-Fi. When the network
  path breaks, CodeBot starts to repair it after 1.5 seconds and tries for up to 60 seconds. Before, it dropped the
  connection after 15 seconds and loaded everything again.
- A break shorter than 5 seconds does not show. A longer break shows "Reconnecting". A server that is off shows
  "Offline" after about 60 seconds.
- A large answer on a slow connection does not end the connection. Each part of it now shows that the server is there.
- After sleep or a network change, the connection gets the same time to come back.
- A network that breaks often does not use up the repairs. After one stable minute, the count starts again.
- When the connection breaks while you send a message to an agent, CodeBot sends the message again after the
  connection is back. The server uses the message only one time.
- A CodeBot server on Linux holds a lost connection for up to 10 minutes. Before, it ended the connection after 60
  seconds.
