### Fixed

- The switches in Settings > Advanced and the browser switch now change what the agents can use. Before, an agent
  kept the tools of a feature that you turned off, for example the browser or Computer Use.
- Agents get the tools of a GitHub account that you connect in Settings > Connectors, and Git in their terminal
  signs in with it. Before, the connection showed as ready but no agent could use it.
- Computer Use gives its tools to the agents again, and an agent can name the macOS permission that is missing.
- The agents can use the Python and Node.js that you install in the settings of the server.
- The turn limit and the time zone of the server settings now apply to the agents.
- A model that you hide or rename in the settings is now hidden or renamed in the model picker and in the choices of
  the agents too, and the models of your own endpoints are in the picker.
- An agent in Claude gets the MCP servers of your Claude Code setup again.
- An MCP server that does not start, or that needs a new sign-in, now shows as failed with its name. Before, only the
  chat got a raw error text.
- The browser profile of an agent ("own" or a named one) works: its sign-ins and cookies are separate from the shared
  browser, and its proxy carries its pages. Before, each agent used the shared browser without the proxy.
- "Clear browser data" and the deletion of a browser profile now remove the cookies and the sign-ins.
- A proxy that does not answer or refuses the sign-in is shown in the browser profiles and in the error of the page.
- When you turn the browser off, its open tabs close at once.
- HTML pages show again: the visual replies of agents, HTML and PDF file previews, and your own HTML backdrops.
  Before, the frame stayed empty.
- A message to the bot in Telegram, Slack, Discord or WhatsApp reaches the agent again, and the answer goes back to
  the chat. Before, you could connect the app, but each message got no answer.
- Workflows can start from a message in a chat app and can send their result to a chat app again.
- "Local scripts" in the agent settings works again: a script on this computer can send a message to an agent that
  allows it.
- MCP servers that you installed from the catalog get the new version of their setup when the app starts.
- In the server settings, a click on the open section goes back to the first page of the section.
- The Browser tab of the side panel shows the open tabs, their titles and the address at once. Before, it could say
  "No browser tabs" while tabs were open, and the address stayed on the first page.
- The live picture of every browser tab moves again, also of a tab behind another one. Before, only one tab was live,
  and the pages in the other tabs acted as if nobody looked at them.
- When you close a browser tab, the question of the agent to take control of it ends too.
- The chat list shows the last message of an agent again. Before, it kept your own message there.
- "Export" in the CRM asks where to save the file and then saves it, and "Save image" in your profile works. Before,
  the app said "Exported", but there was no file.
- New files show in the Library at once. Before, this could take a minute.
- In the Explorer, Escape and Enter close the name field of a new or renamed file again.
- Your own messages stay easy to read in each color with the glass window.
- The buttons and tabs in the top row are in the middle again on macOS 26 and later. Before, some were cut at the top.
- The rows of a short CRM table keep their normal height.
- With the background blur off, the menus of the workflow canvas and the cards over a chat are solid. Before, the text
  under them showed through.
- A new terminal tab comes into view when the row of tabs is full.
- A webhook trigger of a workflow tells you when its address comes. Before, the button looked as if it did nothing.
- When a click of an agent opens a message box on a page, the agent now reads the message and can answer it. Before, the
  agent waited without a result, and the tab stayed blocked.
- A web page goes on after you answer its message box. Before, the page stayed frozen until you opened it again.
- The Browser tab shows a page while it still loads. Before, it said "Connecting to the page" until the end.
- When a page asks if you want to leave it, the question has a text.
- The size of a file and other small texts in your own messages are easy to read.
- An agent can remove a skill again. Before, it always got an error.
- An agent that makes a project with agents that you already have now puts these agents in the project, and it gets
  the number of the project for its next steps. Before, the agents stayed where they were and nobody said so.
- In a narrow chat, the row of a waiting agent answer no longer writes its texts over each other.
- "Show all" no longer appears below a text that is already complete.
- The text of small buttons has its small size again, for example in the CRM, the Library, the Marketplace and
  My computers.
- You can drag files from the Finder into a chat again, also into a side chat and a workflow, files into a page of the
  browser, and folders into the folders of an agent. Before, the app showed an error or took an empty file.
- A file of more than about 12 MB that you add to a chat with the + button gets in. Before, the app said that the
  frame was too large.
- A voice recording of more than about six minutes becomes text. Before, the app lost it with an error.
- The display stays on while an agent uses your computer. Before, it went off and the agent stopped.
- An agent that you make for a chat app stands in the "Integrations" section of the sidebar again.
- The routines of a group chat open again on a computer that you connect to: you can see, change, run and delete them,
  and a webhook starts them.
- The Dock icon has the color that you choose under "Logo color".
- Agents and the app work behind a company network or a virus scanner that checks secure connections with its own
  certificate. Before, chat apps, downloads, servers and some agent programs did not connect there.
- The command line tool `codebot-cli` is in the app again.
- An agent that reads a video without captions gets the text of its sound.
- When your data does not open, for example because a newer version of CodeBot saved it, a window tells you why and what
  you can do. Before, the app stopped without a message.
- When you add a file that is too large with the + button, the app says so at once. Before, it read the complete file
  and then showed "Invalid attachment data."
- The lists of choices on web pages open in the Browser tab. Before, a click did nothing, and Enter could send the form.
- Buttons on web pages that ask for a file open the file window, also in a part of another site, and you can drop files
  on pages that have only a drop area.
- The color that you choose for a project shows on its folder in the chat list.
- The people of a project no longer show an error on a computer whose server is not set up.
- The name of a file in a message is only cut when it is too long.
- A local address such as `localhost:3000` opens in the Browser tab when you type it without `http://`.
- A right-click on a page in the Browser tab shows a menu again: copy a link, a picture or its address, cut, copy,
  paste, select all.
- One table with a very long name no longer hides all tables of an agent, and you can delete it.
- Live pages without their own background are white again, and their previews show the complete left side.
- Links in a live page open in your browser again. Before, a click did nothing.
- A live page that asks "Delete?" waits for your answer. Before, no question came, and the page deleted at once.
- A live page shows the pages of other sites in it, such as a video or a map. Before, their place stayed empty.
- A download from a live page has its correct name and asks where to save it. Before, a second download was lost.
- When you type a complete address in the Browser tab, that address opens. Before, a page of the same site that you
  had open before could open.
- The CRM shows the complete text of a change that an agent suggests.
- Times have the same form everywhere, for example "7:16 AM".
- The text in the fields of windows has the size of the other text, and the model of a project looks like the other
  fields.
- The window that helps when CodeBot does not open, and the window that shows while CodeBot takes over the data of an
  older version, open again. Before, only a message box came, or nothing. It also says when your data file is damaged.
- The mark of the chosen AI provider in the first setup is easy to see.
- The "Blank canvas" card of a new workflow has its picture again, and the templates show times as the rest of the app.
- Picture in Picture of the Browser tab shows the page again. Before, the small window stayed black.
- The small window that helps with a macOS permission for Computer Use shows its steps again. Before, it showed the
  complete app. The frame around the window that an agent uses shows again too.
- Tools from the Marketplace that need Node.js also start on a computer without Node.js.
- The export guide on Settings > Import can be read and saved again.
- Versions of AI providers that are known to fail are refused again.
- The Dynamic Island shows the button that stops an agent when you point at its row, and the parts of the Dynamic
  Island and the agent dock react to the pointer.
- An agent that sends a form in the browser gets the next page as its answer. Before, it often got the old page and
  could send the form again.
- A browser tab no longer keeps its address as its name when another tab changes its name at the same moment.
- An agent no longer gets an error message for each website that has no icon.
- In the light look, a switch that is off is easy to see in the agent settings.
- The install of Hermes no longer says that it failed when it worked.
- CodeBot no longer downloads OpenCode or Pi for your own model or an API key when the program is already on the
  computer.
- When an agent asks for an approval, the chat moves so that the buttons are visible. Before, the message field could
  cover them.
- When an agent sends a form, the chat list and the notification show the title of the form, not only the name of its
  first field.
- In a long chat, no empty space or covered message shows near a question or an approval after the start of the app.
- Server settings > Transfer takes everything that you choose: also the settings of the server and of the agents, the
  messages of group chats, the workflows, the shared skills, the webhook routines and the choices of the members.
  Before, the export left these out and did not say so.
- When you remove a member from a server, the notification choices and the pinned chats of this member are removed too.
- The windows to save and to choose a transfer file have correct titles. Before, they showed internal names.
- A slider in the reminder of Usage keeps its new value when you move it with the mouse. Before, only the arrow keys
  saved it. The handle of a voice or video player also moves the place when you drag it.
- A video in a chat shows its first picture. Before, it was an empty box until you played it.
- Server settings > Local servers shows the GPU, the memory, the loaded models and the last error of each machine.
  Before, these values showed nowhere.
- A Hermes agent with "_" in its name can be imported.
- Storage > All files goes back to the overview when you click "Storage" again.
- The window that links a Telegram chat and the pages of the connectors show their complete texts and buttons.
- Settings > Appearance gives each theme its own name. Before, "Dark" and "Light" were there two times.
- A long instruction of an agent no longer pushes the title out of a new chat.
- Texts with a number say "1 file", "0 of 1 reply in" and "Every hour", not "1 files", "0 of 1 replies in" and
  "Every 1 hours".
- Server settings > Transfer says which parts stay on the old server.
- With the side panel open, the search field of a chat (Command+F) is over the chat again. Before, it was over the side
  panel, half below its tabs. It also no longer covers the model name.
- When you drag a file over a thread in the side panel, the thread shows "Drop files to attach". Before, the hint of the
  main chat covered both chats, and you could not see where the file goes.
- When a file cannot be attached, the full reason shows. Before, it was cut after some letters.
- A CSV or Markdown file in the message field and in the queue has its own label ("CSV", "MD"). Before, it was "TXT".
- In a narrow side panel, the four buttons at the top of the group chat settings are in two rows of two.
- In the web app, the window "Update" of a Marketplace agent shows the changed skills with "Keep" and "Replace". Before,
  the list could be empty.
- The cards on "Where will CodeBot run?" have room for their text. Before, a long text ran out of the card.
- On the page "Local servers", the bars for load and memory have the same length.
- The web app opens chats, the Marketplace and all pages of the server settings again. Before, the page stopped, because
  it called parts that only the desktop app has.
- In the web app, Schedule, the group chats, the Marketplace and the chat apps follow the switches of the server
  ("Advanced features").
- Server settings > Sharing: the sign-in with your own account shows a window where you open the page, copy its address,
  paste the answer or cancel. Before, you could not cancel or paste. Each switch for a member has a visible name.
- In the web app, "Duplicate agent" opens the copy, also over a group chat. A new agent stays open after a reload.
- When your last chat is gone, the web app does not open an agent that you have hidden.
- A new thread, routine, workflow step or leftover job starts with an agent of the left bar. Before, it could start with
  an agent that you have hidden.
- Schedule shows the complete time in each day of the week view. Before, a time such as "12:59 AM" lost its end.
- The page "Permissions" of an agent names the switch for Computer Use only when this switch is there.
- The line between the chat and the side panel goes to the bottom in the tab of a file too.
- "New channel" works again in the web app. Before, the whole page stopped.
- The web app fits a phone better: the bars of Workflows no longer cover each other, "Run workflow" stays in the window,
  the template cards show their text, an open thread uses the full width, and Vault, Providers and the settings keep
  their buttons and names in the window.
- On a phone, a new group chat opens after you make it.
- When Workflows or Threads cannot load, the page says why and has "Try again". Before, the page stayed empty.
- When Schedule cannot load, the message is a small bar. Before, it filled the page.
- An error message of the server settings has a full background, so that you can read it.
- While an agent replies, its open settings stay as they are. Before, the app read the storage, the browser profile and
  the permissions again at each step of the reply, and these rows could go away and come back.
- When the Vault, the browser profiles or the members of a server cannot load, the page says so and has "Try again".
  Before, it looked empty, or it said "No members match this search".
- On a slow connection, the Library and the server settings show that they load. Before, they looked empty.
- With "Reduce motion" on, the next date of a routine shows completely. Before, its end could be cut.
- After you delete a routine, no error message shows. The history of a routine shows only its own runs.
- In the web app, a chat that cannot load says why and has "Retry", and its message field no longer asks you to set up a
  provider.
- When a group chat cannot load, its title stays, and the message has a normal size and a "Retry" button.
- In the web app, a page that needs time to load shows a sign. Before, it was empty.
- A member of a server sees how much storage their agents use. Before, the storage page said "0 B" and "Nothing stored
  yet", also when the agents had files.
- When you can only read the chats of an agent, a note takes the place of the message field. Before, you could write a
  message that the server refused. The Threads page offers only agents that you can give work to.
- In the web app, the buttons of a sound file stay in one row. When a sound or a video cannot be played, its card says so.
- When your access to a server ends, the web app no longer shows the names of its group chats.
- When the web app cannot load your servers, it says so and has "Try again". Before, it showed the help for a first
  server.
- The left bar no longer says "Connecting…" for a server that has another version, or "No agents yet" before it knows
  the agents.
- In the light look, amber and green texts are easy to read, for example "Waiting for you", "Not connected" and the
  warnings. Texts on blue buttons and marks are white.
- In the light look, the CodeBot logo has its eyes in "What’s new" and in the window to join a server, and the picture
  of a shared agent shows its name and description.
- An empty checkbox is easy to see, and its mark is white.
- The note about a new update in the left bar shows its complete text.
- Error texts have a red that is easier to read, in the dark and in the light look.
- The hints and reasons in the list of AI providers show completely, for example "Finish the sign-in if a browser page
  opens". Before, their end was cut.
- The audit log of a server shows each change completely, also in a narrow window.
- In a narrow chat, the row of a routine or of a message to an agent shows the complete name. Before, it could show only
  one letter.
- The label of a file in the message field, for example "DOCX", is complete.
- A picture below a text in a message has a small space above it.
- The short descriptions of the apps in the Marketplace are complete, also in a narrow window.
- A size of 100 MB or more shows without a decimal place, so that the progress of a download fits its card.
- A long page name at the top of a page, or a long server name, ends with dots. Before, it was cut in the middle of a
  letter.
- After "Commit & push" or "Commit, push & PR", the window stays open until the end and shows the result, the link of the
  pull request, or why the push did not work. Before, it closed after the commit, and nobody saw that a push failed.
- When a push does not work, a second try sends the commit that you already have. Before, it said that there was nothing
  to commit. When the remote has newer commits, the app says so in plain words.
- In a narrow window, the bar at the top of a workflow shows all its buttons, also "Stop", and the tools no longer lie
  over the zoom buttons.
- The activity chart on the Usage page shows the names of the days completely in a narrow window.
- The example texts in empty fields look like examples. Before, they looked like text that you typed.
- The menu of the settings always shows the page that is open. Before, it could be hidden at the edge.
- A settings page no longer moves down by itself when it opens in a small window.
- In the light look, you see which page is open in the left bar and which view is on in the Library.
- The web app on a phone shows the names in the Vault, all choices for the notifications, the complete titles in the
  settings and the Marketplace, and the path and the names of the folders in the Library. Before, they were cut or lay
  over each other.
- In the settings of the web app, the scenes for "Backdrop" stand next to each other. Before, they were one tall column.
- In a narrow list of files, the name of the chat becomes shorter first, so that the agent and the date stay complete.
- In a narrow chat, the lines about ended requests and about a chat that could not be made shorter are complete.
- "What's new" and the Help menu show the news up to this version. Before, the newest entry was version 0.79.0. The news
  now come with each release.
- A web page that asks for a folder gets a window for folders. Before, it got the window for files, and the page then
  received nothing.
- The download button of "Custom provider" says that it downloads OpenCode, and the page shows how far the download is.
- The email fields of a customer in the CRM say when a text is no email address. An old text stays until you change it.
- The windows for a new login, a custom provider, a voice server and other forms start in the first field. When a window
  closes, the keyboard focus goes back to the button or menu that opened it.
- An agent can use a login right after you saved it in the Vault for the agent. Before, it could ask for the password
  again.
- A routine from another app shows its time in words, for example "Every day at 2:00 AM". Before, it showed a rule for
  computers, for example "Cron 0 2 * * *". A routine that runs one time in another year shows the year.
- A link to a file in a folder with a space in its name, such as `My Work`, opens the file. Before, the chat showed
  the raw text of the link.
- A file link with a line number shows the type of the file.
- A suggestion of an agent in the CRM shows the values that it changes, for example the old and the new email address.
  Before, it only named the field.
- A click on a headline in the Help menu opens the news of that version. Before, each headline opened the news of the
  version that you use.
- The Escape key closes only the open list or menu. Before, it also closed the page below it, for example the form for
  a new agent or the side panel, and it removed the selection in the Library.

### Changed

- A browser tab shows the icon of its site. Before, it showed the picture of the agent. The name of the agent shows when
  you point at the tab. The tabs of another computer show the agent as before.

### Removed

- Settings > Keyboard no longer lists "Switch to the next project", "Split the panel" and "Close the panel". These
  shortcuts did nothing. You can give their keys to other shortcuts now.
