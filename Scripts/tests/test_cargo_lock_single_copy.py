"""Each git-pinned crate resolves to one copy in Cargo.lock."""
from collections import Counter
from pathlib import Path
import re
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
LOCKFILE = ROOT / 'Cargo.lock'


def package_entries(text):
    """Return the (name, source) pair of every `[[package]]` entry; source is None if absent."""
    entries = []
    for block in text.split('[[package]]')[1:]:
        name = re.search(r'^name = "([^"]+)"$', block, re.MULTILINE)
        source = re.search(r'^source = "([^"]+)"$', block, re.MULTILINE)
        entries.append((name.group(1), source.group(1) if source else None))
    return entries


def git_crates_with_extra_copies(text):
    """Names of crates with a `git+` source that occur more than once in the lockfile."""
    entries = package_entries(text)
    counts = Counter(name for name, _ in entries)
    git_names = {name for name, source in entries if source and source.startswith('git+')}
    return sorted(name for name in git_names if counts[name] > 1)


class CargoLockSingleCopyTests(unittest.TestCase):
    def test_lockfile_has_git_pinned_crates(self):
        entries = package_entries(LOCKFILE.read_text())
        self.assertTrue(any(source and source.startswith('git+') for _, source in entries),
                        'Cargo.lock has no git-sourced package, so this check proves nothing')

    def test_each_git_pinned_crate_has_exactly_one_entry(self):
        self.assertEqual([], git_crates_with_extra_copies(LOCKFILE.read_text()))

    def test_a_duplicated_git_crate_is_reported(self):
        text = LOCKFILE.read_text()
        name, _ = next((n, s) for n, s in package_entries(text) if s and s.startswith('git+'))
        duplicate = (f'\n[[package]]\nname = "{name}"\nversion = "0.0.0"\n'
                     'source = "registry+https://github.com/rust-lang/crates.io-index"\n')
        with tempfile.TemporaryDirectory() as directory:
            copy = Path(directory) / 'Cargo.lock'
            copy.write_text(text + duplicate)
            self.assertEqual([name], git_crates_with_extra_copies(copy.read_text()))


if __name__ == '__main__':
    unittest.main()
