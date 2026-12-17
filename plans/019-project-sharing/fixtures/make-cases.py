import itertools, json, os

WHO = ["own", "adm", "powner", "mem", "gone"]
PLACE = ["active", "archived", "outside"]
FILE = ["ok", "damaged", "noindex"]
OWN = ["none", "view-picked-0", "chat-picked", "view-all", "chat-all", "manage-all"]
EVERYONE = ["none", "view-picked", "chat-picked", "view-all"]
ACCESS = ["none", "view", "chat", "manage"]
CAP = [True, False]
STARTED = ["none", "visible", "hidden"]
RANK = {"none": 0, "view": 1, "chat": 2, "manage": 3}
OWN_ENTRY = {
    "view-picked-0": ("view", False, False, []),
    "chat-picked": ("chat", False, True, ["t1"]),
    "view-all": ("view", True, False, []),
    "chat-all": ("chat", True, False, []),
    "manage-all": ("manage", True, False, []),
}
EVERYONE_ENTRY = {
    "view-picked": ("view", False, False, ["t2"]),
    "chat-picked": ("chat", False, False, ["t2"]),
    "view-all": ("view", True, False, []),
}


def deciding(own, everyone):
    """The one entry that decides: the own entry, else the Everyone entry, else none. Never a mix."""
    if own != "none":
        return OWN_ENTRY[own]
    if everyone != "none":
        return EVERYONE_ENTRY[everyone]
    return None


def answer(who, place, file, own, everyone, access, cap, started="none"):
    closed = ("none", "none", False, [], 0)
    if who == "gone":
        return closed[:4] + (1,)
    if who in ("own", "adm"):
        return ("manage", "full", True, [], 2)
    if file == "noindex":
        return closed[:4] + (3,)
    if place == "outside":
        return (access, "full" if access != "none" else "none", access != "none", [], 4)
    if who == "powner":
        return ("manage", "full", True, [], 5)
    if file == "damaged":
        return closed[:4] + (6,)
    entry = deciding(own, everyone)
    if entry is None:
        return (access, "full" if access != "none" else "none", access != "none", [], 7)
    if place == "archived":
        return closed[:4] + (8,)
    if entry[1]:
        return (entry[0], "full", True, [], 9)
    if not cap:
        return closed[:4] + (10,)
    tasks = set(entry[3])
    if started == "visible":
        tasks.add("t4")
    return (entry[0], "scoped", entry[2], sorted(tasks), 11)


rows = []
for combo in itertools.product(WHO, PLACE, FILE, OWN, EVERYONE, ACCESS, CAP, STARTED):
    level, scope, main, tasks, rule = answer(*combo)
    rows.append([*combo, level, scope, main, tasks, rule])

CHATS = ["main", "t1", "t2", "t3", "t4"]


def level_on(answer_row, chat):
    """The level that an answer gives on one chat."""
    level, scope, main, tasks = answer_row
    if scope == "full":
        return level
    if scope == "scoped" and ((chat == "main" and main) or chat in tasks):
        return level
    return "none"


def entry_level_on(entry, chat):
    """The level that one entry gives on one chat."""
    level, everything, main, tasks = entry
    if everything or (chat == "main" and main) or chat in tasks:
        return level
    return "none"


def wider(first, second):
    """True when answer `first` gives more than answer `second`."""
    if RANK[first[0]] > RANK[second[0]]:
        return True
    order = {"none": 0, "scoped": 1, "full": 2}
    if order[first[1]] > order[second[1]]:
        return True
    if first[1] == "scoped" and second[1] == "scoped":
        return (first[2] and not second[2]) or not set(first[3]) <= set(second[3])
    return False


checked = {"P0": 0, "P1": 0, "P2": 0, "P3": 0, "P4": 0, "P5": 0, "P6": 0}
for row in rows:
    who, place, file, own, everyone, access, cap, started, level, scope, main, tasks, rule = row
    got = (level, scope, main, tasks)
    entry = deciding(own, everyone)
    today = (access, "full" if access != "none" else "none")

    checked["P0"] += 1
    assert (level == "none") == (scope == "none"), ("P0 level and scope disagree", row)

    if who in ("own", "adm"):
        checked["P2"] += 1
        assert (level, scope) == ("manage", "full"), ("P2 owner or admin reduced", row)
    if who == "gone":
        assert (level, scope) == ("none", "none"), ("P2b a person who is not a member has access", row)

    shared = who == "mem" and place != "outside" and entry is not None
    if shared:
        checked["P1"] += 1
        plain = place == "active" and file == "ok" and cap
        for chat in CHATS:
            given = entry_level_on(entry, chat)
            if chat == "t4" and started == "visible":
                given = entry[0]
            has = level_on(got, chat)
            assert RANK[has] <= RANK[given], ("P1 more on one chat than the deciding entry gives", row, chat)
            if plain:
                assert has == given, ("P1 not exactly what the deciding entry gives", row, chat)
        if scope == "scoped":
            assert RANK[level] <= RANK["chat"], ("P1 manage with a pick", row)
        without = answer(who, place, file, own, everyone, access, cap, "none")[:4]
        if started == "hidden":
            assert got == without, ("P1 a hidden started chat changes the answer", row)
        if started == "visible":
            assert got[0] == without[0], ("P1 a started chat changes the level", row)
            assert got[1] == without[1] and got[2] == without[2], ("P1 a started chat changes the scope kind or the main chat", row)
            assert set(got[3]) - set(without[3]) <= {"t4"} and set(without[3]) <= set(got[3]), ("P1 a started chat adds more than itself", row)
        if own != "none":
            alone = answer(who, place, file, own, "none", access, cap, started)[:4]
            assert alone == got, ("P1 the Everyone entry changes the answer of a person with an own entry", row)
        for other_access in ACCESS:
            if file == "ok":
                again = answer(who, place, file, own, everyone, other_access, cap, started)[:4]
                assert again == got, ("P1 agent access changes the answer of a shared person", row)

        checked["P3"] += 1
        if place == "archived" or file != "ok":
            assert (level, scope) == ("none", "none"), ("P3 archived, damaged or no index opens for a shared person", row)
        if not cap:
            with_cap = answer(who, place, file, own, everyone, access, True, started)[:4]
            assert not wider(got, with_cap), ("P3 an old client gets more than a new client", row)

    if who == "mem" and not (place != "outside" and entry is not None):
        checked["P4"] += 1
        if file == "noindex":
            assert (level, scope) == ("none", "none"), ("P4 no index must close", row)
        elif file == "damaged" and place != "outside":
            assert (level, scope) == ("none", "none"), ("P4 damaged file must close agents in a project", row)
        else:
            assert (level, scope) == today, ("P4 a person without an entry lost or gained access", row)

    if not shared:
        checked["P6"] += 1
        assert got == answer(who, place, file, own, everyone, access, cap, "none")[:4], ("P6 a started chat counts without a deciding entry", row)

    if who == "powner":
        checked["P5"] += 1
        if file == "noindex":
            assert (level, scope) == ("none", "none"), ("P5 no index must close", row)
        elif place == "outside":
            assert (level, scope) == today, ("P5 project owner outside the project is a plain member", row)
        else:
            assert (level, scope) == ("manage", "full"), ("P5 project owner reduced", row)

print("principle checks passed:", sorted(checked.items()))


INPUTS = [
    ["who", WHO], ["place", PLACE], ["file", FILE], ["ownEntry", OWN], ["everyoneEntry", EVERYONE],
    ["agentAccess", ACCESS], ["capability", CAP], ["started", STARTED],
]
ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"
answers = []
codes = []
for row in rows:
    result = row[8:]
    if result not in answers:
        answers.append(result)
    codes.append(ALPHABET[answers.index(result)])
assert len(answers) <= len(ALPHABET)
document = {
    "version": 2,
    "about": "Test data only. Row number n (from 0) is the n-th combination of the inputs in the order below; "
             "the last input changes fastest. codes[n] is the letter of its answer.",
    "inputs": INPUTS,
    "answerColumns": ["level", "scope", "main", "tasks", "rule"],
    "answers": {ALPHABET[index]: answer_row for index, answer_row in enumerate(answers)},
    "count": len(rows),
    "codes": "".join(codes),
}
path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "project-sharing-cases.json")
with open(path, "w") as out:
    json.dump(document, out, indent=1)
    out.write("\n")

check = json.load(open(path))
sizes = [len(values) for _, values in check["inputs"]]
for number, combo in enumerate(itertools.product(*[values for _, values in check["inputs"]])):
    index, left = [], number
    for size in reversed(sizes):
        index.append(left % size)
        left //= size
    decoded = [values[i] for (_, values), i in zip(check["inputs"], reversed(index))]
    assert decoded == list(combo)
    assert check["answers"][check["codes"][number]] == rows[number][8:], number
print("file read back and decoded:", len(check["codes"]), "rows,", len(answers), "different answers,", os.path.getsize(path), "bytes")
print(len(rows))
by = {}
for row in rows:
    by[row[-1]] = by.get(row[-1], 0) + 1
print(sorted(by.items()))
