import sys
from pathlib import Path

# The prepare modules are plain scripts in the parent folder, not an installed package.
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
