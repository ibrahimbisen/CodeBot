### Fixed

- A new agent on another computer appears much sooner. The server answers when the agent exists and starts the
  agent's AI provider in the background. The server must also be on this version.
- The use of another computer (CPU, memory, disk) shows while that computer is busy. Before, the reading waited behind
  the agents of that computer and timed out after 15 seconds. The server must also be on this version.
- Two people can make agents on the same server at the same time. Before, the second one waited for the first.
- A new project made again after a failed try does not make a second copy of the project.
- Fewer requests go to the server after a new agent or a new project is made.
