### Fixed

- The open button of a dev server that a custom script starts, such as `python3 server-plan/serve.py`, now opens the page of the server, not the folder list of the port. When the root page of a server is a folder list, CodeBot finds the subfolder with the page (by the command, the server name, or the newest page) and shows it under the server name. CodeBot also uses the local page that an agent links in a reply, and agents are told to always give the page when they start a server.
