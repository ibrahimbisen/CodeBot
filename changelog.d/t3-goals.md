### Added

- Goals for a chat. Type `/goal <what done looks like>` and the agent keeps working, turn after turn,
  until it says the goal is met. A bar above the message box shows the goal, its status and the
  automatic turns used, with Stop and Resume. The goal stops when the agent needs you (a question,
  an approval or `GOAL_BLOCKED`), when a turn fails or is stopped, at a usage limit, when you send a
  message, or after the maximum number of automatic turns (20; change it with `/goal max <turns>`).
  `/goal stop` and `/goal clear` stop or remove the goal. Goals work for agents on this computer in
  the new app.
