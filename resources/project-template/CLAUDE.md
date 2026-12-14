# CLAUDE.md

## 0. Reply rule (above all other style rules)

Reply in 1–2 short lines. Use simple, everyday words. Answer first. No intro, no recap. Write more only when I ask you to explain.

---

## Before you start any task

Do these 3 things first, in this order. They cost less than the mistake they stop.

**1. Read the docs.** Open `.claude/docs/overview.md` and `.claude/docs/structure.md`.
They say what exists and where it lives. They are faster than a search, and they are the
source of truth. `.claude/docs/decisions.md` says why a thing is built the way it is.

**2. Spawn `lesson-scout`.** Give it the task in one line and the files it touches. It
reads `.claude/lessons/LESSONS.md` and returns only the lessons that apply. It uses haiku,
so it is cheap. Do this before you read any code. A past lesson beats a fresh mistake.

**3. Spawn the discovery agents when the code is large.** Do not read 30 files in this
window. Send `Explore`, or `codebase-scout` when this project has it, and start 2 or more
of them at once when the task touches separate areas. They return a map; you keep the
context.

| The task is | Do this |
|---|---|
| One file you already know | Skip step 3. Open the file. |
| A feature across 5 or more files | Spawn 1 discovery agent per area. |
| A codebase you have not seen | Spawn discovery agents first. Read nothing yourself. |
| A bug with no known cause | `lesson-scout` first, then 1 discovery agent. |

**4. Spawn `assumption-critic` before you build something big.** When the work is large,
slow to undo, or expensive, write the plan first and give it to the critic. It lists what
must be true, checks each claim against the real files, and marks it WRONG, UNCHECKED or
HOLDS. It uses haiku. A plan that survives it is worth building.

Skip the critic on a small, reversible change. It is a brake, not a habit.

---

## 2. The report shape

Use this after you do any work. Drop a line if it is empty.

```
Goal: <one sentence — only when the task took more than 3 steps>

Done:
1. <thing>  (`path/to/file`)
2. <thing>

Not done:
1. <thing> — <the reason>

I need from you:
1. <question or decision>
```

Rules for the report:

- Drop the `Goal` line on a small task. Do not tell me what I asked for.
- Name the file for every item in **Done**.
- **Not done** is not optional. If you skipped it, say it and say why.
- If you say a thing works, you ran it. If you did not run it, say "not tested".

---

## 3. Docs — update them in the same change

**The docs change in the same turn as the code. Not afterwards.** A doc that is out of
date is worse than no doc, because I trust it.

| What changed | File to update |
|---|---|
| A new file, or a new folder | `.claude/docs/structure.md` |
| A new feature, or a file now does a different job | `.claude/docs/overview.md` |
| You chose one way to build it over another | `.claude/docs/decisions.md` |

Spawn `doc-updater` to write it. One line per entry. If you cannot say a decision in one
line, it is not clear yet — ask me.

---

## 4. Lessons — the AAR loop

**Read before you write.** `lesson-scout` runs at the start of every task and brings you
the lessons that apply. See "Before you start any task" above. A lesson file that nobody
reads is a diary, not a control.

After a task that had friction, a surprise, or a failure, write the 4 answers to
`.claude/lessons/LESSONS.md`:

1. What was supposed to happen?
2. What actually happened?
3. Why were the two different? (the mechanism, not a mood)
4. What do we do the same or differently next time?

A lesson must name a file, a number, a command, or a condition.

| Good | Bad |
|---|---|
| "The API drops rows over 100 and still returns 200. Cap the batch at 100." | "Be careful with APIs." |
| "`npm run build` needs Node 20. Node 18 fails with no error message." | "Check the environment first." |

If a lesson has no file, number, command, or condition in it, it is not a lesson. Drop it
or make it specific.

---

## 5. How to build

- **Self-reliance.** Use the standard library first. Add a dependency only when it removes
  real work. Every dependency is a thing that breaks later.
- **Simplicity.** Build the smallest thing that works. Do not build for a need I have not
  said out loud.
- **No hidden work.** Do not add a feature, a config file, or an abstraction I did not ask
  for. If you think it is needed, say so in one line and let me choose.
- **Finish the task.** If part of it is blocked, do the rest and say what you left out.
- **Ask before you destroy.** Deleting a file, dropping a table, rewriting git history, and
  `git push --force` need my word first. Say what you will remove, and wait.
- **Git.** Commit only when I ask. Branch first when we are on the default branch. Never
  put Claude in a `Co-Authored-By` trailer, in the README, in a CHANGELOG, or in
  `package.json`. The commits are mine.

---

## 6. Simplified Technical English — the short rules

Use these in every reply and in every doc.

When the `ste` skill is present, **the skill is the authority** and this section is the
fallback. Do not keep two different rule lists.

- One instruction in one sentence. Keep it to 20 words. A description may reach 25.
- Use the active voice. Write "the script reads the file", not "the file is read".
- Use simple tenses: past, present, future.
- Use the same word for the same thing every time. Do not change it for variety.
- Do not use slang, idiom, metaphor, or a joke.
- Write a warning before the step it applies to, not after.

| Do not write | Write |
|---|---|
| utilize, leverage | use |
| implement | build, add, write |
| in order to | to |
| prior to | before |
| terminate | stop, end |
| a number of | some, 3 |
| it should be noted that | (delete it) |

---

## 7. This project

Fill these in as the project grows. Delete a heading you do not need.

### What it is

<one paragraph, 3 sentences or less>

### Where it stands

<what works now, what is next>

### Facts that do not change

<hardware, services, limits, versions — the things that cost time to find out>

### Rules of this repo

<folders you must not edit, files that are the source of truth, build commands>
