### Added

- Share a project with members of the same server. In Project settings, tab People, pick a member, a level (view,
  chat or manage) and the chats that the member may read. Chats that are not picked stay hidden in the lists, the
  search, the events and the notifications. A member can leave a shared project.
- When a share ends or a chat is unticked, the turns that the member started in those chats stop. Their waiting messages do
  not start and do not join a running turn, also when the change comes at the same moment.

### Changed

- A project owner now has `manage` on the agents that an admin put into their project.
- The Everyone role gives no access to an agent that it does not list. The older text said `manage`.

### Security

- A person who reads only some chats cannot use the owner's signed-in browser or connected tools, also not when they
  ask an agent in a channel or a group chat. This person cannot make or change the routines of a channel.
- The rules for Members stay for the people of a shared project: they cannot approve a request of an agent that another
  person made, also not with "Can manage". These rules now also hold when a Member asks an agent in a channel.
- A chat pick does not hide the memories of the agent, the files in its folders, the session files of the provider,
  and, unless the folder lock is Strict, the rest of the computer. Cost is not limited for each member.
- A damaged or missing share file gives no access through a share.
- On an older build the share file is ignored: shares give no access, and a share entry no longer narrows a role
  grant, so a person with a role or Everyone grant on an agent reads all its chats again.
