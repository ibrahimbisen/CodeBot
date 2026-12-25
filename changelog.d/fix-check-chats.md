### Fixed

- Agents can use their data tables again. Before, each table tool failed with "CodeBot is not ready."
- An agent that gives work to a channel gets the result back in the chat that asked for it. Before, the
  result stayed in the channel and the agent never heard of it.
- Agents can read the API keys of the Vault that you let them use, ask you for a key and save it in the
  Vault. Before, an agent did not see the keys of the Vault, and a key that you gave it did not get there.
- When you turn on Routines, Channels, Marketplace or Chat apps, agents get the tools of that feature at
  once. Before, these tools stayed hidden from them.
- A chat shows a note when an agent adds or changes an item in the Vault.
- A question of an agent ends when you close its thread. Before, the question stayed open.
- A message box of a website (alert, confirm, prompt) no longer stops an agent. Before, the page and the
  agent waited for a minute and the step failed.
- A browser tab whose page crashed loads again when you or an agent use it. Before, the tab stayed dead.
- A password or a card that an agent fills stays out of screenshots, recordings and the view of people who
  watch from another computer until the page is left.
- An agent can fill a card of the Vault into a page after you accept it.
- Agents see their own notes about a website, the errors of a page and their finished downloads.
- A sign-in on a page that keeps its address counts as signed in. Before, the agent asked you to take over.
- The browser screenshots of an agent have the size of the page. Before, they were four times too large on
  a Retina display.
- A browser tab that you name with @ goes to the chat. In a channel, an agent uses only its tabs
  of that channel and the tabs that you give it.
- Stop ends a running browser step of an agent at once.
- An event or a run of a routine that you send into a running turn keeps its meaning and its waits.
  Before, the agent read it as a new planned run.
- A step of a workflow tells the agent how the run started.
- When an agent reaches its usage limit and only work in a channel waits, it changes to its backup model too,
  and the channel says which model works now. Before, the work waited without a note.
- After a change of the model or the account, an agent starts a new session in its channels. Before, it tried to
  go on with the old session.
- The queue of a chat says when the agent works in a channel first.
- The read marks of your channels stay when you sign in.
- A chat goes on when the program of its AI provider ends by itself. Before, a chat with an added account or
  with "Workspace only" access worked forever, and its queue stopped.
- Work in a channel ends when the program of the AI provider ended. Before, it stayed open until the app
  started again.
- "Restart" of a provider that works waits for the running turns, shows that it waits, and you can cancel it.
  Before, it gave an error.
- A queue that waited while you edited a message goes on after a restart of the app.
- An agent goes on after you sign in to its added account again.
- An agent whose folder was in use is deleted when the folder is free. Before, the delete waited until the
  next start of the app.
- A chat that waits because of the limit of working chats starts when a place is free or the limit is higher.
- A click of an agent that opens a new page no longer fails now and then with "could not read candidates".
- A new agent that one of your agents makes gets the access, the folder and the section of the agent that
  makes it.
- Agents can see which models and accounts they can give to a new agent or use as a backup.
- An agent at its usage limit goes on when the limit ends, also when the AI provider does not say the time.
  Before, CodeBot could only guess it.
- An agent at its usage limit changes only to accounts with a plan, never by itself to a key that you pay
  per use, and it also changes when only the limit of its model is used up.
- The setup of an added account (variables, program, start options) works. Before, it was saved, but the
  account ran with the setup of the provider. It also goes away with the account.
- An agent that waits for a thread no longer hears that the thread ended while its background work still runs.
- A routine that a person in another time zone asks for runs at the time of that person. Before, it used the
  time zone of the server.
- When you delete an agent, the data of its own browser goes too, and an open workflow shows at once that
  the agent is gone.
- When an AI provider stops a tool call, the tool stops and its card goes away.
- "Duplicate agent" on a joined computer makes one copy, also when the connection ends before the answer.
- After a crash, the chat names the AI provider that stopped. Before, it showed an internal name.
- A turn of an ACP provider (Grok, OpenCode, Cursor, Copilot, Hermes, Mistral and others) can work longer than
  an hour. Before, it failed after 60 minutes.
- Questions and plans of Grok come to the chat as cards. Before, you never saw them.
- Stop works at once while a question or an approval of an ACP provider is open.
- "Workspace only" agents of ACP providers no longer ask for each command and each tool of CodeBot.
- The chat says when Grok, OpenCode or Copilot tries again after an error. An error of Copilot is no longer
  shown as its answer.
- A chat goes on when its AI provider lost the session: CodeBot opens a new one with the history. Before,
  each message failed.
- Hermes and OpenCode start again after they lost their own server. Before, each message failed until you
  started the app again.
- A provider that needs longer than 30 seconds to start, or to open a long chat, gets the time. Before,
  CodeBot stopped it.
- Each chat of Gemini, Mistral and older versions of Hermes has its own process, so the chats do not disturb
  each other.
- A chat stays open while a subagent of OpenCode works in the background.
- Cursor gets the tools of CodeBot also in a project where they were switched off in Cursor.
- The chat says when an MCP server did not start for an ACP provider.
- Custom agents show their settings, their usage and their history.
- The use of leftover limits counts the AI accounts that people on your server add for themselves.
- An agent that goes on with another AI provider gets the last commands and file changes of the chat too.
- The model list says when Codex uses another source of models from its own settings. A change of these
  settings works without a restart of the app.
- An update of the app waits until a sign-in or the start of an AI provider ends, and it no longer waits for a
  turn that the provider lost.
- An agent can use the Chrome tabs that a person shares with a message.
- When a model of your own endpoint is too small for OpenCode, the chat says so.
- In a group chat, an agent gets only the new messages with each task. Before, each task brought the whole
  recent chat again, which used up the usage limit faster.
- A message that you send while an agent works, and that the running turn does not take, shows in the queue at
  once, so you can change or delete it. Before, the chat showed it like a sent message.
- The usage page shows the cost of Claude Opus 5.6, Claude Sonnet 5.6 and Claude Fable 5.2.
- CodeBot sees when you sign in to Grok or Pi in a terminal, and then connects it by itself.
- When CodeBot cannot start, the download button opens the page of the release. Before, the browser showed
  "404 Not Found".
- When the agents of a routine are connected, the answer of one agent goes on to the next one. Before, the
  connection was saved, but the next agent never got work.
- A search hit in your own message is readable. Before, the word was a black box.
- When you send a message while an old part of the chat is open, the chat goes to the newest messages. Before,
  the answer showed above your question, right after the old messages.
- The search in a chat works while the agent answers. Before, it showed 0/0 until the answer was complete.
- When the sign-in of one of your AI accounts ends during a task, the task goes on with the next account.
- OpenCode gets more time when it still loads. Before, you had to connect it again.
- When a new version of an AI provider's program does not start, CodeBot goes back to the version before. An
  update waits until the agents of that provider have no work.
- CodeBot shows the account and the usage limits of Grok, and the usage limits of Gemini and Cursor.
- You can send a message to Grok and Gemini while they work. A message that the agent did not read before it
  ended goes back to the queue.
- When Gemini reaches a usage limit or loses its connection, the chat shows an error with the reason, and
  another account or model can take over. Before, the error looked like a normal answer.
- When Google must check your account, the chat has the link for it.
- Stop ends a turn of Gemini at once. A long step of Gemini without a sign of work is no longer stopped after
  5 minutes.
- When a saved key of Gemini or Cursor does not work, the provider says so and asks for another one.
- A large picture is made smaller before it goes to Grok, Gemini, Cursor, Kimi and the other ACP providers.
  Before, they got the full file, which some models refuse.
- After a sign-in with another account or a new key, CodeBot reads the usage limits at once. Before, the old
  limits stayed for up to 4 minutes, and agents counted with them.
- When the sign-in of a provider ends, its "Workspace only" agents stop to use it too.
- Grok starts without its feedback questions, its own workflows and turn summaries when you did not turn them
  on. Before, they were on as soon as Grok had a settings file.
- The first custom agent that you add is in the model list at once, and the last one that you remove leaves it.
  Before, this needed a restart of the app.
- When a step with an AI model fails in a workflow, it says why: a used-up limit, a sign-in that ended, no
  connection or the words of the provider. Before, each failure had the same sentence.
- A model step with ChatGPT uses another provider that is ready when ChatGPT is off or not signed in.
- The tokens of workflow steps, memory reviews and learned skills count in the usage.
- When the lead of a group chat reached its limit, the chat goes on with the lead's backup model or waits for
  the new limit. When the lead cannot answer for another reason, the notice names it.
- Pictures and videos that Grok makes show in the chat. "Grok Imagine" works in workflows, also with your own
  pictures, a transparent background and a video.
- The details of a background command that ended show its last output. Before, they always said that no output
  was saved.
- When ChatGPT no longer has the saved session of a chat, or has put it in its archive, the chat goes on with
  its history. Before, each message failed with "thread not found".
- A message that you send in the moment when a provider stops, or while it still ends a stopped turn, is sent
  again a little later. Before, it failed or stayed in the queue.
- When a provider gives no answer in time at the start of a turn, the message no longer shows as failed while
  the agent already works on it.
- When a provider refuses the chosen model because of its limit or your plan, the next account or the backup
  model takes over at the start of a turn too.
- A chat with Claude that failed to start once works again with your next message. Before, each message failed
  with "Unknown Claude thread" until you started the app again.
- When you change or remove an MCP server, open chats with Claude use the change with the next message.
  Before, they kept the old servers for up to 15 minutes.
- When you clear, archive or delete a chat with Claude, its process and its background commands end. Before,
  they ran until you closed the app.
- When Claude stops while it has background work, the agent says what stopped and goes on.
- A message that Claude did not read before its process ended goes back to the queue.
- When Claude gives no sign for 15 minutes, or for 60 minutes while a tool runs, the turn ends with an error.
  Before, the chat showed "working" without an end.
- A question or an approval of Claude goes away when nobody waits for the answer any more.
- When the process of one chat with Claude ends, your other chats with Claude go on.
- Claude works in chats when your Claude settings name a cloud account (Amazon Bedrock, Google Vertex), a
  gateway or a program for the key. Before, CodeBot showed the models, but each message failed.
- "Ultra" effort works in a chat with Claude that is open already. Before, it needed a new process.
- A step with Claude in a workflow sees its pictures. Before, it got only the text.
- CodeBot deletes the settings files of a chat with Claude when Claude no longer needs them.
- The task list of Claude shows as the plan of the chat. Before, it did not show at all.
- When an MCP server asks something in a chat with Claude, you see a card. Before, the answer was "no" without
  a word to you.
- The app tells you when an MCP server did not start for Claude. A server that you signed in works at once.
- When another provider goes on with a chat of Claude, it gets the work steps too, not only the messages.
- You can open the transcript of a Claude subagent after a restart of the app. A subagent that goes on after
  the restart keeps its card.
- When you write a message instead of an answer to the plan of Claude, Claude gets your message.
- Agents with ChatGPT know their saved memories, the other agents of their section, the saved logins and the
  file map of a project. Before, none of this reached ChatGPT: an agent could save a memory, but never saw it
  again by itself.
- When ChatGPT gives no sign for 15 minutes, or for 60 minutes while a tool runs, the turn ends with an error.
  Before, the chat showed "working" without an end.
- When ChatGPT cannot start its sandbox for an agent with "Workspace only", the message says what to do.
- Agents with Claude and "Workspace only" can use git with your connected GitHub account. Before, git asked for
  a sign-in.
- When you connect or disconnect GitHub, agents with Claude, Pi, DeepSeek, OpenRouter, Inception and Muse use
  the change with their next start. Before, they kept the old connection until you started the app again.
- When an agent attaches a file while a message comes in, the message stays in the chat. Before, it was lost.
- A page that a thread of an agent shows also stays in the main chat.
- An agent can put files into a new folder of your Library, opens a listed file with its right path, and sees
  the files of workflows.
- An agent hears what is wrong with the schedule of a routine, for example the hour or the day. Before, it
  heard only that the schedule is wrong.
- When an agent adds or tests an MCP server that needs `npx`, it waits until CodeBot installed its own runner.
  Before, the test failed on a new computer.
- When you say yes to a skill suggestion after you started a new chat, the agent gets the chat that the
  suggestion is about.
- CodeBot refuses a damaged picture for an agent or a group chat. Before, it showed an empty picture.
- An agent sees which browser profile it uses, and it hears which of your local skills CodeBot cannot read.
- Claude stays signed in when CodeBot starts again or updates. Before, the check of the account at the start
  could use up the sign-in, and you had to connect Claude again.
- When the balance of your Claude account is empty, the chat says what to do.
- When you delete a routine that a webhook starts, its signing secret also leaves the keys of the agent.
- The write check of agents with Claude and "Workspace only" covers more kinds of paths.
- When a script on a web page never ends, the Browser tab can load the page again or open another address.
  Before, Reload did nothing for 30 seconds and then failed, and the tab stayed stuck.
- An agent hears in its time limit that a web page hangs, and what to do. Before, one click could take 2
  minutes.
- An agent leaves a browser tab alone as soon as you take it over.
- Dev servers, projects and pictures that an agent works with follow the access level of the agent. An agent
  that asks before it runs a command also asks before it starts a dev server.
- CodeBot asks you before the setup script of a project runs by itself for the first time, and again after its
  command changes.
- Agents with Claude work as usual when another Claude Code session started CodeBot. Before, they ran as a part
  of that session.
- A goal of a chat (`/goal`) ends when the agent says that it is met, or stops when the agent needs you or asks
  a question. Before, CodeBot did not see the answer and sent the agent on until all automatic turns were used.
- A goal goes on after a message of another agent; before, it stood still and said "working". After a restart
  of the app it says that it stopped, with a button to go on.
- When you paste a long text into a terminal while its program does not read, CodeBot goes on. Before, a few
  more keys froze the app until the program ended.
- The notification of a routine that runs in its own thread shows the start of the answer. Before, it said only
  that the agent finished.
- A command that prints a lot of text in a terminal no longer stops the whole window. CodeBot reads only as much
  as it can show, and Ctrl+C works at once.
- Plan mode in a chat with Claude stays on until you approve the plan: also for a message that waits in the
  queue, after a restart of the app, and when your message joins work that runs already. Before, Claude could
  change files in these cases. After you approve, the rest of the work runs without plan mode.
- When another provider or another computer takes over a message in plan mode at a usage limit, the agent hears
  that it must only plan.
- When CodeBot closed, restarted or crashed while an agent worked on your message, the chat says that the work
  stopped. Before, the message stood there without an answer and without a word.
- CodeBot saves only the new messages of a chat after each turn. Before, it saved all your recent messages of
  the chat again two or three times for each turn, so its database grew fast in long chats. CodeBot removes
  the old copies in the background.
- The switch "Run the setup script when a new chat starts" works: the setup script starts when you begin a new
  thread or a new chat with an agent of that folder. Before, nothing happened.
- In a chat with an agent of a project, links to files of the project open, pictures of the project show in the
  answer, and the file list shows the folder of the project. Before, CodeBot looked only in the private folder
  of the agent.
- A file link also opens when the agent worked in a folder inside the project and names the file as it saw it
  there.
- An agent of a project with a folder lock sends only files that it may open to other agents and group chats.
- An agent can name a file in its own folder when it sends the file to another agent. Before, this failed.
- What an agent writes in the first moment of its work stays in the chat: its plan, its first steps, and the
  answer or the error of a very short turn. Before, it could vanish until you opened the chat again, and an
  agent with open steps in its plan sometimes stopped.
- No message and no answer goes missing from a chat. Before, a message or an answer could be missing when
  CodeBot read the chat, or added a line to it, in the moment in which an agent started or ended its work.
- When an agent answers another agent, the note about it stays in the chat of the agent that answers. Before,
  the note left the chat until you opened it again.
- The text of an answer comes without delay in long chats, and CodeBot needs less processor time for it.
- Agents start independently of each other. Before, when the AI provider of one agent was slow or gave no answer
  at the start, no other agent could start, and Stop, "New chat" and group chats waited too.
- While CodeBot makes the long chat of an agent with Pi, DeepSeek, OpenRouter or Inception shorter, the other
  agents go on. Before, all agents stood still, sometimes for minutes.
- A message that you send in the moment in which an agent starts to work joins that work. Before, it waited
  until the agent was ready.
- The list of your AI accounts shows at once which account the agents use now. Before, the mark could stay on an
  account at its limit until the next task.
- When an agent calls a CodeBot tool with a field that the tool does not take, the answer names the field, so
  the agent corrects its call at once. Before, it only heard "Remove unsupported profile fields.".
- When a new version of CodeBot is required, the screen "Update required" shows, and the update installs as soon
  as no agent works. Before, the screen never showed.
- When CodeBot starts, the folders of the Library lose their entries of deleted agents and files. No file is
  deleted. Before, these entries stayed.
- In a long group chat, the agents get a summary of the older messages that do not fit into their task. A small
  model writes it after an answer, so agents seldom wait for it. Before, they got only the newest messages.
- A chat with Gemini goes on when an MCP server does not start, or when Google refuses one of its tools: Gemini
  works without this server, and CodeBot tells you which one it is. Before, each message failed.
- When Gemini loses a message, CodeBot sends it one more time after 3 minutes. Before, the chat showed "working"
  for 15 minutes and then an error.
- A file change of Gemini that you allowed no longer shows as failed when Gemini made it.
- When Gemini ends its answer while a command or a subagent of it still runs, the chat shows "Waiting for
  background work…", and then the result in a new answer. Before, the chat never showed that result, and
  CodeBot ended the program after 5 minutes, also while the command ran. A run of a routine waits for its command.
- A chat that stays open while it grows past 100 messages keeps its old messages. Before, they left the window
  with each new message and did not come back when you scrolled up, until you opened the chat again.
