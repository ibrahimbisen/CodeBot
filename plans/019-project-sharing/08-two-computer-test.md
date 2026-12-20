# 08. The test on two computers

For the user. 10 steps. About 20 minutes. Do it before the release.

## What you need

- **Computer A**: the Mac mini. It runs the server. You are **Olga** here (the owner).
- **Computer B**: a second computer with the same new build. You are **Ben** here. Ben is a normal member of the
  server, not an admin.
- Both builds come from the branch `feature/project-sharing`.

Write "OK" or what you saw next to each step. If a step fails, stop and tell the step number.

## Steps

1. **Computer A.** Make a project "Test Share" with one agent, "Atlas". In the main chat of Atlas write
   `main secret PINEAPPLE`. Start a chat "Open chat" and write `hello open`. Start a chat "Secret chat" and write
   `secret word MANGO`.
   *You see: three chats with your words in them.*

2. **Computer B.** Look at the project list and search for `MANGO`.
   *You see: no "Test Share", and no result.*

3. **Computer A.** Open Project settings, then the tab **People**. Press **Add people**, pick Ben, choose
   **Can view**, press **Choose chats**. Tick only "Open chat". Press **Share**, then **Save**.
   *You see: the box "What picking chats does not hide", and "1 of 3" next to the chats.*

4. **Computer B.** Wait some seconds. Do not restart the app. Open "Test Share".
   *You see: the mark "Shared by Olga" and "View only". Only "Open chat" is in the list. The main chat of Atlas says
   it is not shared with you.*

5. **Computer B.** Open "Open chat". Then search for `MANGO`, `PINEAPPLE` and `Secret chat`.
   *You see: `hello open`, and no box to write. The searches find nothing.*

6. **Computer A.** Write `open live` in "Open chat". Then write `MANGO again` in "Secret chat".
   *On B you see: `open live` shows at once. Nothing shows for the secret chat, and there is no unread mark.*

7. **Computer A.** In People, change Ben to **Can chat** and press **Save**. **Computer B.** In "Open chat" write
   `ben here`.
   *You see: the agent answers on both computers. In a new chat of Ben, ask the agent to search its history for
   `MANGO`: it finds nothing and says that some chats are left out.*

8. **Computer B.** In "Open chat" ask: `count slowly from 1 to 200, one number per line`. While the agent writes,
   **Computer A** opens **Change chats** for Ben, unticks "Open chat" and presses **Save**.
   *You see: on B the chat closes with "This chat is no longer shared with you", and the agent stops writing.*
   Then tick "Open chat" again on A. It comes back on B.

9. **Computer A.** Remove Ben from People and press **Save**. *On B you see: "Test Share" and Atlas are gone.* Then
   share again with **All chats, also new ones** and **Can view**. *On B you see: all chats, also "Secret chat".*
   On B, open the project menu and press **Leave project**. *You see: the project goes. Ben is no longer in People.*

10. **Computer A.** Quit the app. Open the file `codebot-project-shares-v1.json` in the data folder (ask the
    coordinator for its place), copy it, delete the last `}` in the original and start the app.
    *You see: you work as before, Ben sees nothing of the project, and People says the list cannot be read.*
    Put the copy back and restart: the shares are back.

## Pass

Every "You see" happened. The searches for `MANGO` and `PINEAPPLE` in steps 2 and 5 found nothing.
If the agent in step 7 repeats a secret from its memories, that is a stated limit, not a failure; tell the
coordinator.
