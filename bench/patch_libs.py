"""Cargo configuration that takes every craft-libs crate from the checkout named on the command line."""
import pathlib, sys, tomllib
print('[patch."https://github.com/storytold/craft-libs"]')
for f in sorted(pathlib.Path(sys.argv[1]).glob('**/Cargo.toml')):
    if 'target' in f.parts: continue
    p = tomllib.loads(f.read_text()).get('package')
    if p and p['name'].startswith('craft-'): print(f'{p["name"]} = {{ path = "{f.parent}" }}')
