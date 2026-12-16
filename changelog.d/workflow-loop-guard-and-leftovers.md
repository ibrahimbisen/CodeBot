
### Changed

- A workflow with a Message trigger no longer starts from a message that its own runs made, also not through other
  workflows. A person who writes many messages is no longer skipped without a sign: a safety limit of 60 starts in
  10 minutes shows a notice.
- A File output can go to an external disk, iCloud Drive and a Cloud Sync folder. Only admins see the File choice, and
  the editor says why a path is refused.
- An approval that only the owner can answer shows the text "Approve this in the CodeBot app" in WhatsApp or
  Telegram, with no buttons.
- The "agent is using this tab" mark shows on your own Mac too, and stays for the whole turn.
