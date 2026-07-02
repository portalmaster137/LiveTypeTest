"""Live, character-by-character CLI chat.

One person runs the host (``python -m livechat host ...``); others connect as clients
(``python -m livechat client ...``). Each participant sees one editable box for themselves
and one read-only, wrapping box per other participant, updated live as anyone types.
"""

__version__ = "0.1.0"