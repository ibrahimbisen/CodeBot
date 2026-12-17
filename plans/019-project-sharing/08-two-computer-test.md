# 08. The final test on two real computers

For the user. Plain steps. About 45 minutes. Do it before any release.

## What you need

- **Computer A**: the Mac mini. It runs the server. You are **Olga** here (the owner).
- **Computer B**: a second computer (the MacBook or a Windows PC) with the same new build. You are **Ben** here.
- Ben is a normal member of Olga's server. Not an admin.
- One phone with the phone app, signed in as Ben (for part 9). Optional.
- Both builds come from the branch `feature/project-sharing`. Do not use the release channel.

Write "OK" or what you saw next to each step. A step that fails: stop, take a screenshot, tell the coordinator the step
number.

## Part 1. Set up (computer A)

1. Make a project "Test Share". Put two agents in it: "Atlas" and "Scout".
2. In Atlas's main chat write: `main secret PINEAPPLE-1`. Wait for the answer.
3. Start a chat of Atlas named "Open chat". Write: `hello open`.
4. Start a chat of Atlas named "Secret chat". Write: `secret word MANGO-2`. Attach a small text file named
   `mango-file.txt`.
5. Check the folder lock of the project. Set it to **Strict**.

## Part 2. Before sharing (computer B)

6. Ben does not see "Test Share". Ben does not see Atlas or Scout. **Expected: nothing.**
7. Search for `MANGO` and `PINEAPPLE`. **Expected: no result.**

## Part 3. Share with picked chats (computer A)

8. Open Project settings of "Test Share". **Expected: a tab "People".**
9. Press "Add people". **Expected: Ben is in the list. You (owner) and admins are not.**
10. Pick Ben, level "Can view", press "Choose chats".
11. **Expected: "Only the chats I pick" is selected and nothing is ticked. A box "What picking chats does not hide"
    is visible.**
12. Tick only "Open chat" under Atlas. The count says "1 of …". Press "Share", then "Save".

## Part 4. What Ben sees (computer B). Do not restart the app.

13. **Expected within some seconds: "Test Share" shows with the mark "Shared by Olga", "View only", "Some chats".**
14. Open the project. **Expected: Atlas and Scout show. The chat list has only "Open chat".**
15. Click Atlas. **Expected: the text "The main chat of Atlas is not shared with you". No history. No box to write.**
16. Open "Open chat". **Expected: you read `hello open`. You cannot write.**
17. Search for `MANGO`, `PINEAPPLE`, `Secret chat`, `mango-file`. **Expected: no result.**
18. Look at the sidebar row of Atlas. **Expected: no preview text of a message.**
19. No error message popped up in steps 13 to 18.

## Part 5. Live (both computers side by side)

20. A: write `MANGO-3 live` in "Secret chat". B: **nothing changes**. No unread mark, no notification.
21. A: write `open live` in "Open chat". B: **the message shows without a reload.**
22. A: rename "Secret chat" to "Renamed MANGO". B: nothing shows.

## Part 6. Let Ben chat

23. A: People tab, set Ben to "Can chat". **Expected: with the Strict lock, no trust question.** Save.
24. B: the box to write shows in "Open chat". Write `ben here`. The agent answers. A sees it.
25. B: in Atlas (closed main chat) press "New chat". Write: `Search your history for the word MANGO and tell me what you find.`
    **Expected: the agent finds nothing about MANGO in its history.** (It may still know things from its memories, and it can read its own old session files if you tell it to; both are
    stated limits. Write down what it says.)
26. A: the new chat of Ben shows in the project. In "Change chats" for Ben it is ticked and marked "Started by Ben".
26b. A: untick it, confirm "Hide it", Save. B: **the chat that Ben started is gone for Ben.** A: tick it again, Save.
26c. A: Server settings, Roles: give Ben "view" on Atlas through a role. B: **Ben still sees only the picked chats.**
    A: open People: a warning says that Ben has access through a role and that the pick limits it.
26d. B: try to open the remote desktop of the server. **Expected: not allowed** (unless you set remote desktop to
    "all members"; then People shows a red warning that Ben can see every chat on the screen).
26e. A: in the chat that Ben can read, ask the agent to search its history for a word that is only in a chat that
     Ben cannot read. **The agent does not find it** and says that chats were left out. A: ask the same in a chat
     that is not shared. **The agent finds it.**
27. B: ask the agent in "Open chat" to do something that needs an approval (for example: "run `ls` in the project
    folder"). **Expected: Ben gets the approval question and can answer it.** A sees the same question.

## Part 7. The trust question (computer A)

28. Set the folder lock of the project to **Open**. Open People, set Ben to "Can view", Save. Then set Ben to "Can chat",
    Save. **Expected: the dialog "These people can use this computer through the agents". Enter does not confirm.**
29. Press Cancel. **Expected: Ben stays on "Can view".**
30. Set the lock back to **Strict**. Set Ben to "Can chat". Save.

## Part 8. Change and stop

31. B: in "Open chat" ask for a long task (for example: "count slowly from 1 to 200, one number per line").
32. A: while the agent writes, open "Change chats" for Ben, untick "Open chat", Save.
33. B: **Expected: the chat closes with "This chat is no longer shared with you". The agent stops writing on A.**
34. A: tick "Open chat" again, Save. B: it is back.
35. B: quit the app. A: remove Ben from People, Save. B: start the app. **Expected: "Test Share" and its agents are
    gone.** Ben's own chat from step 25 is still in the project on A. If you share again, it is not ticked.
36. A: share again with "All chats, also new ones", "Can view". B: all chats show, also "Renamed MANGO" and the main
    chat. (This proves "all" works.)
37. B: project menu, "Leave project". **Expected: the project goes.** A: Ben is no longer in People.

## Part 9. Old app and phone

38. Phone as Ben, with a `picked` share (do steps 10 to 12 again): **Expected: Atlas and Scout do not show on the
    phone. No notification for any chat.**
39. With an "All chats" share: **Expected: Atlas and Scout show on the phone, not grouped in a project.**
40. If you have an older desktop build on a third computer, signed in as Ben: with a `picked` share it shows nothing
    of the project, and **its own project list is still complete**.

## Part 10. Reconnect

41. B: turn Wi-Fi off. A: change Ben's chats (tick "Renamed MANGO"). B: turn Wi-Fi on. **Expected: without a restart,
    "Renamed MANGO" shows in the list.**
42. Do step 41 once on each connection kind that you use (direct and relay), if you can choose.

## Part 11. Safety net

43. A: Server settings, Audit. **Expected: rows for shared, level changed, chats changed, stopped, left, and the trust
    confirmation (if you confirmed). No chat title and no message text in them.**
44. A: quit the app. Make a copy of the file `codebot-project-shares-v1.json` (the coordinator tells you the folder).
    Open the original in a text editor, delete the last `}`, save. Start the app.
    **Expected: Olga works as before. Ben sees nothing of the project. People says the list could not be read.**
    Put the copy back and restart. **Expected: the shares are back.**

## Pass

Every "Expected" was met, and steps 7, 17, 20, 22 and 38 showed **nothing**. If the agent in step 25 repeated a secret
from a memory, that is the stated limit, not a failure; tell the coordinator so that the page text can be checked.
