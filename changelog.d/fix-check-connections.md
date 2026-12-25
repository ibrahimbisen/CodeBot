### Fixed

- CodeBot does not stop any more when a person on another computer asks one of your agents, and that agent looks for
  other agents, writes to one of them or changes a group chat. Before, every other computer then waited without an end,
  your own app could stop too, and the computer still looked online. Only a restart helped.
- A second server on your computer works from your other computers, from your phone and for the people you invite.
  Before, they always saw it as offline.
- The models of a custom agent show. Before, their list never came, and CodeBot could stop.
- The server menu shows a new, changed or removed computer without a restart. After sleep, a network change, a lost
  connection or a time without the account service, CodeBot reads your list of computers again, and it also does this
  every 15 minutes while you use the app. Before, a change that happened in that time stayed out of the menu until the
  next start.
- Files and pictures from the shared folder of another computer open again. Before, a `Shared/…` link or picture in a
  chat on a joined computer always gave the error "Route not found".
- The picture of a joined computer shows in the server menu. Before, only its first letters were visible.
- A computer that starts without a network, for example after a power cut, is online as soon as the network is back.
  Before, it could stay offline for up to 10 more minutes.
- A file that you send to a joined computer, or open from it, shows how much is done, and "Stop" ends the transfer.
  Before, the bar stayed at 0% until the end, and after "Stop" the other computer went on sending the file.
- When an owner gives a member an agent, or takes it away, the member sees the change at once. Before, the list of the
  member stayed the same until the member connected again.
- An agent gets its browser tab back when the person who controls it from another computer or phone disconnects or
  closes the app. Before, the agent waited without an end.
- When an owner takes an agent away from a member, the live picture and the control of its browser tabs end at once.
  Before, an open live picture went on.
- The live picture of a browser tab opens again after several tries that did not connect. Before, four such tries
  blocked every new one until the other computer started again.
- When the owner removes a person from a computer, the apps of the other members connect again by themselves. Before,
  such an app sometimes stayed on an error until its user connected again by hand.
- On a joined computer, the browser of an agent works from your computer: the browser panel shows its tabs, and the
  buttons to open, close, control and look at a tab act on that computer. Before, these buttons acted on your own
  computer, or did nothing.
- "Stop all remote control" ends the control of your computer. Before, the other computer connected again by itself
  about one second later.
- A person who loses the right to control your computer is disconnected at once, also when you change the setting "who
  can control". Before, an open remote control went on.
- You get a notification when somebody starts to control your computer. When "Ask on this computer" is on, CodeBot comes
  to the front with the question. Before, there was no notification, and the question could stay behind other windows.
- Remote control of a Mac whose display is asleep turns the display on first, and the display stays on while you look at
  it. Before, the picture could stay black.
- Settings shows at once who controls your computer now.
- Remote control says clearly when your role does not permit it. Before, it said that the owner declined.
- When the person at the other computer stops your remote control, CodeBot says so. Before, it said "Remote control
  failed. Reconnect and try again.".
- Remote control connects again after your own computer was asleep. Before, it gave up.
- The Vault of a joined computer shows changes at once. Before, you had to open the page again.
- When you come back to CodeBot, it asks the computers that were offline again at once. Before, such a computer could
  stay "offline" for up to 5 more minutes although it was online.
- CodeBot installs an update on a Mac also while a second server runs on this computer. Before, it always said that
  another CodeBot process is still running.
- An update, the question before you quit, and the rule for a closed lid know when an agent works on another server of
  this computer. Before, CodeBot could restart in the middle of that work.
- You can delete a server on this computer that your account does not know any more. Before, this gave an error.
- A server on this computer registers with your account later when the account service did not answer at the start.
  Before, it waited until you restarted CodeBot.
- When you sign out, or sign in with another account, the connections to the computers of the old account end at once.
  Before, they stayed open, and the app went on to show those computers as online.
- A chat in its own window with an agent of another computer gets new messages also while the main window shows your own
  computer. Before, the window stayed as it was until you opened that computer in the main window.
- A computer that is added, renamed or removed in the first seconds after CodeBot starts, or while the connection is
  down for a moment, shows in the server menu. Before, that change could stay out of the menu for up to 15 minutes.
- The message about an update that cannot be verified names a download page that exists.
- "Restart when idle" and an update that installs by itself wait for a workflow that makes something now, for example a
  picture or a video. Before, the restart stopped the workflow in the middle.
- After a crash during a file transfer, CodeBot removes the parts of the file that were left on the disk.
- "Sign in on this computer" works for a browser tab of a joined computer: you sign in here, and the agent goes on with
  your sign-in there. Before, the button gave an error.
- The settings of a group chat on a joined computer show "Browser" and "Keep memories in this group chat". Before, they
  were missing there.
- The settings of an agent on a joined computer show the shared data tables, and an owner or admin can delete one.
  Before, they were missing there.
- CodeBot does not stop any more when an agent uses the browser at the moment when CodeBot looks for browser tabs that
  nobody uses. Before, the two could wait for each other without an end, and the app answered nothing after that.
- Group chats, routines and the schedule of a joined computer stay in the app when one answer of that computer gets
  lost. Before, they were gone until you opened another server and came back.
- The picture of a remote computer is good again soon after a short break of the network. Before, it stayed poor for a
  long time.
- On a network that loses some packets, the picture of a remote computer no longer stops for one or two seconds.
- You can add a folder to a project on a joined computer. Before, this always gave the error "File not granted. Drop or
  choose the file again."
- The Checker works for an agent on a joined computer. Before, its list stayed empty, and "Start checker" gave an
  error.
- An agent on another computer hears when you press "I’m done" but no sign-in reached that computer. Before, it went
  on as if you were signed in.
- An agent on a joined computer keeps its avatar color and chat color when you change its picture, and a copy of it has
  them at once. Before, they were gone until the list of the agents was read again.
- A side question (BTW) to an agent on a joined computer gets its answer. Before, it always said that the agent did not
  reply.
- The Files panel knows a new agent, and a folder that you just added, at once. Before, it could give an error for up to
  5 seconds, also on a joined computer.
- When you restart another computer while it works, the message names the work in plain words. Before, it showed
  internal names like "agent-turn".
- "Provider settings" in the settings of an agent stay up to date while they are open, for example after a change on
  another computer. Before, they showed the old value until you opened them again.
- A link to a page of another computer, for example http://localhost:3000 from an agent on a joined computer, opens in
  the browser of that agent. Before, it opened a dead page on your own computer.
- When the agents of a computer do not answer any more, your other computers say so at once, and you can restart or
  update that computer from them. Before, a message to it waited for up to 10 minutes, and the restart and the update
  waited without an end.
- When the connection breaks for a moment while another computer installs an update, the update window now waits for
  that computer. Before, it said that the update had failed.
- The page My computers and the update window now say why another computer did not install an update, and give the
  button back. Before, the page showed "Restarting…" without an end or a code such as "download_failed".
- The page My computers shows the normal state of a computer that restarted while you were on another page. Before, it
  still showed "Restarting…".
- "New server on another computer" now says that a Linux server runs an older version of CodeBot that gets no newer
  versions for now. Before, you only saw this after the installation.
- When the computer wakes from sleep, messages from Slack, Telegram, Discord and WhatsApp reach your agents at once.
  Before, the app first had to notice that the old connections were dead, which could take a minute or more.
- When you turn a part of a server on or off, for example Channels or the browser of the agents, the other computers
  show the change when you go back to their window. Before, they showed it only after a restart.
- An error message that comes again now takes the place of the open one. Before, each try to reach a server whose
  agents did not answer added the same message again, and the corner of the window filled with them.
- Other computers can now reach a computer whose clock is ahead by some minutes. Before, that computer looked online,
  but it refused every connection until its clock was right.
- When you drop a folder on the chat of an agent on another computer, the app now says that only files can be attached.
  Before, it only said "Upload failed" and offered to try again.
- A button of a notice no longer covers the text of the notice, for example "Keep this rule" on the page Sharing.
  Before, a part of the sentence was hidden behind the button.
- Windows: the page Remote desktop is back in the server settings. There you choose who can control the computer, stop
  a remote session, and allow access when the computer is locked. Before, the app told you to go to this page, but it
  was missing on Windows.
- The page Remote desktop in the server settings now names CodeBot. Before, it told you to give the macOS permissions
  to "Sunshine.app", which this app does not have.
- The live test on that page only checks that your mouse and keyboard reach the other computer. Before, each click and
  key of the test also went into the app that was open there.
- The page My computers no longer asks for an update of a computer that cannot share its screen, for example a Linux
  computer. It now says so.
- "Ask on this computer" for remote desktop now says that the owner is not asked.
- On a Mac, "Sign in on this computer" also opens a site without a secure connection (http://). Before, the window
  closed at once and CodeBot said that it could not load the page.
- A second server on your computer now keeps its agents, the files of its chats and its data tables in its own folder.
  Before, it used the folder of the first server. Files that you sent in earlier chats still open.
- The Files panel works on a second server that you just made. Before, it gave an error until you restarted CodeBot.
- A second server uses the AI programs that CodeBot already downloaded. Before, it downloaded them again.
- On a second server you can add more accounts for the AI providers, and events that come to a web address work.
  Before, both gave an error.
- The page Audit log of a server on a Linux computer works again. Before, it only showed an error.
- "Update" on the page My computers says when the other computer finds no newer version. Before, nothing happened.
- "Changes & Git" says why it cannot load the folders of an agent, for example when the other computer is offline, and
  "Retry" tries again. Before, it showed the loading sign without an end.
- The browser panel now says itself why it cannot open a page, for example when the agent of a joined computer belongs
  to another person. Before, an error came up in the chat each time you opened the panel.
- Owners and admins can set the page Permissions of a joined computer: who can see, use or manage each agent. A member
  who can manage an agent there can also delete its messages. Before, both were missing on another computer.
- Programs that your agents or the terminal start no longer get the settings of CodeBot itself. Before, a development
  version of CodeBot that an agent started could open the data of the installed app.
- When another computer refuses something, for example a sign-in or a change of a setting, CodeBot shows its reason.
  Before, it often only said "Request failed.".
- "Everyone's leftover" on the page Usage works for each member of a joined computer, with their own reminder and jobs.
  Before, it was missing there.
- Owners and admins can now use these parts of a joined computer: the page Customers, custom agents, the ACP registry,
  and "Send answers to" of a routine. Before, all of them were missing there or gave an error.
- Owners and admins can connect GitHub, Slack, Discord, Telegram, WhatsApp and the password managers of a joined
  computer from their own computer. Before, all connections were missing there.
- Codex live voice works with the agents of a joined computer. Before, CodeBot used the transcribed voice chat there.
- "If the account is at its limit" and "If CodeBot was closed at the scheduled time" of a routine with a web address are
  saved on a joined computer, and its runs show. Before, both were missing there.
- You can save a workflow of a joined computer as a file, and start one with a chat message. Before, both were missing.
- A member can ask a joined computer to update CodeBot when its agents are idle, if its owner permits it. Before, the
  setting "Allow updates from server members" had no effect.
- An installation from the agent registry shows its progress until it ends, and "Cancel" stops it. Before, both went
  away after one second.
- You can bring agents from another app, and from Hermes, to a joined computer. Before, the page "Import" was missing
  there.
- You can move agents between your computers: the page "Transfer" of the server settings has "Copy to another server"
  again, and a joined computer has this page too. Before, both were missing.
- A request to a second server on your computer goes on to its end when it takes longer than CodeBot waits for the
  answer. Before, the server stopped in the middle of the work.
- "Agents of my other servers can message agents here" works for a joined computer, and a chat with an agent of a joined
  computer offers the agents of your other computers when you type @. Before, the setting only said "Remote server not
  found.".
- The AI programs that a second server on your computer downloaded for itself no longer take space on the disk.
- A turn of an agent that is over right after its start ends one time only. Before, CodeBot could end it a second time
  as stopped, so a goal stopped and the next message waited.
- CodeBot connects also in a network that does not carry IPv6 completely: messages from Slack, Discord and WhatsApp,
  live voice, joined computers and the sites that an agent opens through your computer. Before, CodeBot waited for the
  IPv6 address of the server and gave up.
- A phone that lost its connection to your computer gets its notifications as pushes after some seconds. Before, they
  came up to 10 minutes late, and some never came.
- In a group chat with other people, you see the questions, the approvals and the progress of the agents on your own
  computer. Before, CodeBot did not know that you are the owner, and showed them only to the other people.
- The live view of a browser tab of an agent on another computer shows its page also when the same tab is open on that
  computer. Before, it stayed at "Connecting to the page…". The other computer needs this version too.
- A live view of a browser tab that stopped, or that got no picture, starts again by itself, and it has the button "Try
  again". Before, you had to close the browser panel and open it again.
- After a start of CodeBot or a break of the connection, the live view of a tab on another computer waits until the
  computer is connected. Before, it could say that this computer does not support a live browser view.
- When a computer is too old to show its browser, CodeBot names the computer, and "Update host" opens its page Updates.
  Before, the browser area stayed empty.
- The small floating browser window no longer starts its picture again at each change of the page title.
- "Add people" and "New group chat" on your own computer show the members of your server with their names and pictures.
  Before, the members were missing there, and in a group chat they had the name "Team member".
- A person who accepted your invitation is a member in "Add people" and "New group chat" at once, and is there one time.
  Before, CodeBot showed new members two times, or offered to invite them again, until its next start.
- Agents on a second server on your computer now have a browser, with its own profiles and sign-ins. Before, each page
  that they wanted to open failed, and the side panel of that server had no browser.
- A computer that stood still for some minutes is online again less than half a minute after it goes on. Before, it
  could stay offline for almost two minutes more.
- The settings of another computer no longer say for a moment that the computer does not send its load.
- When a page does not open in the browser of an agent on another computer, CodeBot says why.
  Before, it said only "Request failed."
- When something fails on another computer that you own or manage, CodeBot now says why.
  Before, it often said only "Request failed."
- When you edit a waiting message on another computer and that message is already gone, the edit ends.
  Before, the edit stayed open with the text "Request failed."
- The text about a deleted routine of a group chat no longer starts with the word "input".
