# Copyright 2026 Brutor AI Ltd.
# SPDX-License-Identifier: Apache-2.0

"""The DCO check of a pull request (CONTRIBUTING.md): every commit of
base..head carries a `Signed-off-by:` trailer that names its author, the
same name and the same address (case aside in the address), as Brutor Agent
Control's contribution check reads it. A merge commit is held to the same
rule.

    python3 dco.py check --repo <checkout> --base <sha> --head <sha>
    python3 dco.py --self-test

Prints one line per commit that fails and exits 1 when there is one.
Standard library only, and git.
"""

import argparse
import re
import subprocess
import sys

SIGNOFF = "Signed-off-by"
PERSON = re.compile(r"^(.*?)\s*<([^<>\s]+)>$")


def git(repo, *args, data=None):
    proc = subprocess.run(["git", "-C", repo, *args], input=data, capture_output=True)
    if proc.returncode:
        raise RuntimeError(
            "git %s failed: %s" % (args[0], proc.stderr.decode("utf-8", "replace").strip()[:300])
        )
    return proc.stdout


def trailers(message):
    """[(key, value)] of the message's trailer block, as git reads it."""
    out = git(
        ".", "interpret-trailers", "--parse", "--no-divider", data=message.encode("utf-8")
    ).decode("utf-8")
    pairs = []
    for line in out.splitlines():
        key, sep, value = line.partition(":")
        if sep:
            pairs.append((key.strip(), value.strip()))
    return pairs


def problem(author_name, author_email, message):
    """Why a commit does not pass, or None."""
    offs = [v for k, v in trailers(message) if k.lower() == SIGNOFF.lower()]
    if not offs:
        return "no Signed-off-by line (sign it off: git commit -s)"
    for value in offs:
        m = PERSON.match(value)
        if (
            m
            and m.group(1).strip() == author_name.strip()
            and m.group(2).lower() == author_email.strip().lower()
        ):
            return None
    return "no Signed-off-by line matches its author %s <%s> (it has: %s)" % (
        author_name, author_email, "; ".join(offs)
    )


def check(repo, base, head):
    base = git(repo, "merge-base", base, head).decode().strip()
    shas = git(repo, "rev-list", "--reverse", "%s..%s" % (base, head)).decode().split()
    failed = 0
    for sha in shas:
        raw = git(repo, "show", "-s", "--format=%an%x00%ae%x00%B", sha).decode("utf-8")
        name, email, message = raw.split("\0", 2)
        why = problem(name, email, message)
        if why:
            failed += 1
            print("%s: %s" % (sha[:12], why))
    if failed:
        print(
            "%d of %d commits fail the DCO check: see CONTRIBUTING.md, 'Sign your commits'"
            % (failed, len(shas)),
            file=sys.stderr,
        )
        return 1
    print("all %d commits signed off by their authors" % len(shas))
    return 0


def self_test():
    who = ("Ada Lovelace", "ada@example.com")
    cases = [
        ("Fix it\n\nSigned-off-by: Ada Lovelace <ada@example.com>\n", None),
        ("Fix it\n\nSigned-off-by: Ada Lovelace <ADA@example.com>\n", None),
        ("Fix it\n\nsigned-off-by: Ada Lovelace <ada@example.com>\n", None),
        (
            "Fix it\n\nSigned-off-by: Bob <bob@example.com>\n"
            "Signed-off-by: Ada Lovelace <ada@example.com>\n",
            None,
        ),
        ("Fix it\n", "no Signed-off-by"),
        ("Fix it\n\nSigned-off-by: Ada Lovelace <ada@example.org>\n", "no Signed-off-by line matches"),
        ("Fix it\n\nSigned-off-by: Ada <ada@example.com>\n", "no Signed-off-by line matches"),
        # A sign-off inside the body, not in the trailer block, does not count.
        ("Fix it\n\nSigned-off-by: Ada Lovelace <ada@example.com>\n\nMore text.\n", "no Signed-off-by"),
    ]
    for message, expected in cases:
        got = problem(*who, message)
        if expected is None:
            assert got is None, (message, got)
        else:
            assert got and got.startswith(expected), (message, got)
    print("dco: %d examples read as expected" % len(cases))
    return 0


def main(argv):
    if argv == ["--self-test"]:
        return self_test()
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=["check"])
    parser.add_argument("--repo", required=True)
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", required=True)
    args = parser.parse_args(argv)
    return check(args.repo, args.base, args.head)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
