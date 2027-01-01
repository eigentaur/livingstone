#!/bin/bash
# Keyboard checks: drive the app with keys, off-screen, and check where the keyboard
# ended up. Each case opens the demo database, presses keys (LIVINGSTONE_KEYS), and at the
# snapshot the app prints a state line (focus, picked row, record, page). A case fails
# when a key went unhandled (the keyboard was nowhere) or the state lacks what it
# expects. Never comes to the front, never touches demo/shop.sqlite (a copy is used).
#
#   tools/keys-check.sh            # all cases, 4 at a time
#   tools/keys-check.sh query      # only cases whose name contains "query"
#   JOBS=1 tools/keys-check.sh     # one at a time (slower, steadier timing)
set -u
cd "$(dirname "$0")/.."
ONLY=${1:-}
JOBS=${JOBS:-4}

cargo build -q -p livingstone --features shots --target-dir target/shots || exit 1
BIN=$PWD/target/shots/debug/livingstone

WORK=$(mktemp -d "${TMPDIR:-/tmp}/keys-check.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
cp demo/shop.sqlite "$WORK/shop.sqlite"

# case NAME "EXPECTED words in the state line" [PREFS=json] VAR=value ...
# Keys: LIVINGSTONE_KEYS="+2500 down down" (+ms waits). Esc in the grid clears the current
# row, ⌘↓ goes to the last loaded row (500 of customers' 800), and ⌘⇧I on the JSON
# hides the record. Most cases open customers with the
# name cell of row 0 current (OPEN), or a query tab on customers (QUERY).
OPEN=(LIVINGSTONE_OPEN=customers LIVINGSTONE_CLICK=0:2)
QUERY=("LIVINGSTONE_SQL=select id, name, country from customers")
# Cases that save change different rows: they share the database, and the app asks
# before it overwrites another's change.
EDIT=(LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=1:3)
CASES=()
case_() { CASES+=("$(printf '%q ' "$@")"); }

case_ grid-arrows          "focus=grid row=2"                     "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 down +200 down"
case_ grid-last-loaded     "focus=grid row=499"                   "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-down"
case_ shortcuts-esc        "focus=grid row=1"                     "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-/ +600 escape +400 down"
case_ shortcuts-question   "focus=grid row=1"                     "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 shift-/ +600 escape +400 down"
case_ record-esc-esc       "focus=grid row=1"                     "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 escape +300 escape +400 down +200 down"
case_ record-enter         "focus=grid row=2 edited=1"            "${EDIT[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 9 +300 enter +400 down"
case_ record-pick          "focus=grid row=1 edited=1"            LIVINGSTONE_OPEN=products LIVINGSTONE_CLICK=1:7 "LIVINGSTONE_KEYS=+2500 cmd-4 +400 enter +400 down +200 enter"
case_ record-long          "focus=record row=2 edited=1"          LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=2:5 "LIVINGSTONE_KEYS=+2500 enter +700 9"
case_ record-long-hidden   "focus=record row=2 record=shown"      PREFS='{"record_sidebar":false}' LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=2:5 "LIVINGSTONE_KEYS=+2500 enter"
case_ record-long-tab      "focus=grid row=2"                     LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=2:4 "LIVINGSTONE_KEYS=+2500 enter +300 tab"
# Two edits, then a click on Discard.
EDITS="+2500 1 +200 enter +300 down +200 1 +200 enter +2500"
DISCARD=(LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=8:3 "LIVINGSTONE_TAPS=5500:843,799")
case_ discard              "edited=0"                             "${DISCARD[@]}" "LIVINGSTONE_KEYS=$EDITS"
case_ discard-undo         "edited=2"                             "${DISCARD[@]}" "LIVINGSTONE_KEYS=$EDITS cmd-z"
case_ discard-undo-once    "edited=2"                             "${DISCARD[@]}" "LIVINGSTONE_KEYS=$EDITS cmd-z +200 cmd-z"
# Several rows (⇧↓): the record changes a column of all of them. ⌘Z takes it back in one
# step and keeps the rows selected. NULL (⌫) goes into every selected row too.
SEVERAL=(LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=20:3)
PICK3="+2500 shift-down +200 shift-down +300"
case_ several-edit         "focus=grid picked=3 edited=3"         "${SEVERAL[@]}" "LIVINGSTONE_KEYS=$PICK3 cmd-4 +400 1 +100 2 +300 enter"
case_ several-edit-undo    "focus=grid picked=3 edited=0"         "${SEVERAL[@]}" "LIVINGSTONE_KEYS=$PICK3 cmd-4 +400 1 +100 2 +300 enter +300 cmd-z"
case_ several-typed-back   "focus=record picked=3 edited=0"       "${SEVERAL[@]}" "LIVINGSTONE_KEYS=$PICK3 cmd-4 +400 1 +200 backspace"
case_ several-untouched    "focus=grid picked=3 edited=0"         "${SEVERAL[@]}" "LIVINGSTONE_KEYS=$PICK3 cmd-4 +400 enter"
case_ several-null         "focus=grid picked=3 edited=3"         LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=20:1 "LIVINGSTONE_KEYS=+2500 right +200 shift-down +200 shift-down +300 backspace"
case_ several-list         "focus=grid picked=3 edited=3"         LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=5:2 "LIVINGSTONE_KEYS=$PICK3 cmd-4 +400 enter +500 down +300 enter +500"
case_ several-save         "edited=0 failed=false"                LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=30:3 "LIVINGSTONE_KEYS=$PICK3 cmd-4 +400 7 +300 cmd-s"
# JSON that isn't a record yet: Save must not take the edit from before it.
BADJSON="+2500 cmd-shift-i +700 cmd-4 +300 7 +300 x +300"
case_ json-invalid-save    "edited=1 failed=true"                 LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=40:3 "LIVINGSTONE_KEYS=$BADJSON cmd-s +700"
case_ json-invalid-close   "edited=1 tabs=1"                      LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=41:3 "LIVINGSTONE_KEYS=$BADJSON cmd-w +700 enter +900"
case_ json-fixed-save      "edited=0 failed=false"                LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=42:3 "LIVINGSTONE_KEYS=$BADJSON cmd-s +500 backspace +300 cmd-s +900"
case_ save-keeps-grid      "focus=grid row=6 edited=0"            LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=6:3 "LIVINGSTONE_KEYS=+2500 enter +200 9 +200 enter +300 cmd-s"
case_ save-keeps-record    "focus=record row=4 edited=0"          LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=4:3 "LIVINGSTONE_KEYS=+2500 cmd-4 +400 9 +300 cmd-s"
case_ save-after-delete    "focus=grid row=1 edited=0"            LIVINGSTONE_OPEN=reviews LIVINGSTONE_CLICK=1:1 "LIVINGSTONE_KEYS=+2500 cmd-backspace +300 cmd-s"
case_ reload-keeps-row     "focus=grid row=499"                   "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-down +300 cmd-r"
case_ deleted-no-edit      "focus=grid row=1 edited=0"            "${EDIT[@]}" "LIVINGSTONE_KEYS=+2500 cmd-backspace +300 enter +300 up +300 down"
case_ record-shift-enter   "focus=record"                         "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 shift-enter"
case_ record-save          "focus=grid row=1"                     "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 cmd-s +800 escape +400 down"
case_ record-view-switch   "focus=grid view=rows row=1"           "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 alt-cmd-2 +700 alt-cmd-1 +700 down"
case_ record-hide          "focus=grid record=hidden row=1"       "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 cmd-i +500 down"
case_ record-json-twice    "focus=grid record=hidden"             "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 cmd-shift-i +500 cmd-shift-i +500 down"
case_ record-no-row        "focus=tables record=empty"            PREFS='{"record_sidebar":false}' LIVINGSTONE_OPEN=customers "LIVINGSTONE_KEYS=+2500 cmd-i"
case_ panes-1-4-3          "focus=grid"                           "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-b +400 cmd-1 +400 cmd-4 +400 cmd-3 +400 down"
case_ pane-1-sidebar-back  "focus=tables"                         "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-b +400 cmd-1"
case_ record-new-table     "row=none record=hidden"               LIVINGSTONE_OPEN=customers "LIVINGSTONE_KEYS=+2500 cmd-1"
case_ record-new-ask       "focus=tables record=empty"            LIVINGSTONE_OPEN=customers "LIVINGSTONE_KEYS=+2500 cmd-1 +300 cmd-i"
case_ record-new-row       "row=0 record=shown"                   "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-1"
case_ record-row-cleared   "row=none record=empty"                "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 escape"
case_ pane-4-record        "focus=record"                         "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4"
case_ quick-look-closes    "focus=grid row=1"                     "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 space +600 escape +400 down"
case_ page-next-prev       "offset=100 row=0 record=shown"        PREFS='{"row_limit":"100"}' "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 ctrl-cmd-right +700 ctrl-cmd-right +700 ctrl-cmd-left"
case_ page-stops-at-end    "offset=700"                           PREFS='{"row_limit":"100"}' "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 ctrl-cmd-right +400 ctrl-cmd-right +400 ctrl-cmd-right +400 ctrl-cmd-right +400 ctrl-cmd-right +400 ctrl-cmd-right +400 ctrl-cmd-right +400 ctrl-cmd-right +400 ctrl-cmd-right"
case_ side-to-tables       "focus=tables"                         "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 alt-cmd-left"
case_ side-tables-grid     "focus=grid row=1"                     "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 alt-cmd-left +300 alt-cmd-right +300 down"
case_ side-record-and-back "focus=grid row=1"                     "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 alt-cmd-right +400 alt-cmd-left +300 down"
case_ side-record          "focus=record"                         "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 alt-cmd-left +300 alt-cmd-right +300 alt-cmd-right"
case_ side-hidden-stays    "focus=grid record=hidden"             "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-i +300 cmd-b +300 alt-cmd-left +300 alt-cmd-right +300 alt-cmd-up +300 alt-cmd-down"
case_ side-query-record    "tab=query focus=record"               "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 alt-cmd-down +300 alt-cmd-right"
case_ side-query-back      "tab=query focus=results"              "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 alt-cmd-down +300 alt-cmd-right +300 alt-cmd-left"
case_ side-sql-to-tables   "tab=query focus=tables"               "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 alt-cmd-left"
case_ side-sql-no-right    "tab=query focus=editor"               "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 alt-cmd-right"
case_ query-new            "tab=query focus=editor"               "LIVINGSTONE_KEYS=+2500 cmd-t"
case_ query-rename         "tab=query name=Top focus=editor"      "LIVINGSTONE_KEYS=+2500 cmd-t +800 double-click@285,54 +300 T o p enter"
# By the line numbers: whole lines, the one it began on and the one under the pointer too.
LINES=(LIVINGSTONE_SIZE=1280x800 $'LIVINGSTONE_SQL=SELECT id\nFROM customers\nWHERE id < 9\nLIMIT 5')
case_ query-lines-click    "marked=10..24"                        "${LINES[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1500 click@279,153"
case_ query-lines-down     "marked=0..37"                         "${LINES[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1500 drag@279,133:279,173"
case_ query-lines-up       "marked=0..37"                         "${LINES[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1500 drag@279,173:279,133"
case_ query-lines-shift    "marked=10..45"                        "${LINES[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1500 click@279,193 +200 shift-click@279,153"
case_ query-lines-text     "marked=9..22"                         "${LINES[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1500 drag@407,133:407,153"
# A bar for each selected statement, and none for one alone or once nothing is selected.
TWO=(LIVINGSTONE_SIZE=1280x800 $'LIVINGSTONE_SQL=SELECT 1;\nSELECT 2')
case_ query-bars           "bars=2"                               "${TWO[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1500 cmd-a"
case_ query-bars-one       "bars=0"                               "${TWO[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1500 click@279,133"
case_ query-bars-gone      "bars=0"                               "${TWO[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1500 cmd-a +200 right"
case_ query-rename-esc     "tab=query name=Query-1 focus=editor"  "LIVINGSTONE_KEYS=+2500 cmd-t +800 double-click@285,54 +300 T o p escape"
case_ query-to-results     "tab=query focus=results row=2 record=shown"  "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 cmd-3 +300 down +200 down"
case_ query-back-to-sql    "tab=query focus=editor"               "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 cmd-3 +300 cmd-3"
case_ query-down-up        "tab=query focus=editor"               "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 alt-cmd-down +300 down +200 alt-cmd-up"
case_ query-down           "tab=query focus=results row=1"        "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 alt-cmd-down +300 down"
case_ query-record-up      "tab=query focus=editor"               "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 cmd-4 +400 alt-cmd-up"
case_ query-esc-esc        "tab=query focus=editor"               "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 escape"
case_ query-cells          "tab=query focus=results row=2 col=1"  "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 down +200 right +200 down"
case_ query-cells-stop     "tab=query focus=results row=0 col=2"  "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 up +200 cmd-right +200 right"
case_ query-cells-first    "tab=query focus=results row=0 col=0"  "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 right +200 cmd-left +200 left"
# In a cell's padding, right by its line: that cell, not the one that was current.
case_ grid-click-edge      "focus=grid row=3 col=3"               LIVINGSTONE_SIZE=1280x800 LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=1:1 "LIVINGSTONE_KEYS=+2500 click@523,248"
# Moving on from a cell's text box keeps what was typed, and what comes next is a new edit.
CELL=(LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=3:3)
case_ typing-down          "focus=grid row=4 col=3 edited=1"      "${CELL[@]}" "LIVINGSTONE_KEYS=+2500 9 9 down"
case_ typing-up            "focus=grid row=2 col=3 edited=1"      "${CELL[@]}" "LIVINGSTONE_KEYS=+2500 9 9 up"
case_ typing-down-typing   "focus=grid row=5 col=3 edited=2"      "${CELL[@]}" "LIVINGSTONE_KEYS=+2500 9 9 down +200 8 8 down"
case_ typing-page-down     "focus=grid col=3 edited=1"            "${CELL[@]}" "LIVINGSTONE_KEYS=+2500 9 9 pagedown"
case_ typing-shift-down    "focus=grid row=4 edited=1"            "${CELL[@]}" "LIVINGSTONE_KEYS=+2500 9 9 shift-down"
# ⇧Return adds a line to the SQL filter and Return runs all of it: two orders are left.
case_ filter-two-lines     "focus=grid row=1"                     LIVINGSTONE_OPEN=orders "LIVINGSTONE_FILTER_SQL=id > 0" "LIVINGSTONE_KEYS=+2500 shift-enter a n d space i d space < space 3 +300 enter +700 cmd-3 +300 cmd-down"
case_ grid-top-stops       "focus=grid row=0"                     "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 up"
# A run without rows takes the ones from the run before away.
case_ query-no-rows        "tab=query results=none"               "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 cmd-a +100 b e g i n +200 cmd-enter +900"
# Only what is selected runs: the first line, by ⇧↓ from its start.
case_ query-run-selected   "tab=query results=1"                  "LIVINGSTONE_SQL=select 1;
select id from customers" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 cmd-up +100 shift-down +200 cmd-enter +900"
case_ new-row              "added=1 row=0 record=shown"           LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=5:3 LIVINGSTONE_MENU=1 "LIVINGSTONE_KEYS=+3500 up +100 up +100 up +100 enter +700"
case_ menu-open-link       "tab=table:customers tabs=2"           LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=5:1 LIVINGSTONE_MENU=1 "LIVINGSTONE_KEYS=+3500 down +50 down +50 down +50 down +100 enter +900"
case_ query-pick           "tab=query focus=results row=none picked=3"  "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 down +200 shift-down +200 shift-down"
case_ query-pick-on        "tab=query focus=results row=4 picked=0"     "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 down +200 shift-down +200 shift-down +200 down"
case_ query-pick-esc       "tab=query focus=results row=3 picked=0"     "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 down +200 shift-down +200 shift-down +200 escape"
case_ query-pick-all       "tab=query focus=results picked=800"         "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 cmd-a"
case_ grid-pick-on         "focus=grid row=3 picked=0"                  "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 shift-down +200 shift-down +200 down"
case_ query-esc-to-results "tab=query focus=results row=0"        "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape"
case_ query-record-esc     "tab=query focus=results row=2"        "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 cmd-4 +400 escape +400 down +200 down"
case_ query-record-toggle  "tab=query record=shown row=0"         "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 cmd-i +300 cmd-i"
case_ bool-popup-pick       "focus=grid row=1 edited=1"            PREFS='{"record_sidebar":false}' LIVINGSTONE_OPEN=products LIVINGSTONE_CLICK=1:7 "LIVINGSTONE_KEYS=+2500 enter +500 down +200 enter"
case_ bool-popup-same       "focus=grid row=1 edited=0"            PREFS='{"record_sidebar":false}' LIVINGSTONE_OPEN=products LIVINGSTONE_CLICK=1:7 "LIVINGSTONE_KEYS=+2500 enter +500 enter"
case_ query-menu-view      "tab=query record=shown row=3"         'PREFS={"record_sidebar":false}' "${QUERY[@]}" LIVINGSTONE_SELECT=3 LIVINGSTONE_RESULT_MENU=pick "LIVINGSTONE_KEYS=+2500 cmd-t +1800"
case_ query-menu-view-open "tab=query record=shown row=3"         "${QUERY[@]}" LIVINGSTONE_SELECT=3 LIVINGSTONE_RESULT_MENU=pick "LIVINGSTONE_KEYS=+2500 cmd-t +1800"
case_ query-last-row       "tab=query focus=results row=799"      "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 cmd-3 +300 cmd-down"

case_ quit-asks            "dialog=true edited=1"                 "${EDIT[@]}" "LIVINGSTONE_KEYS=+2500 enter +200 9 +200 enter +300 cmd-q"
case_ quit-esc-cancels     "dialog=false edited=1"                "${EDIT[@]}" "LIVINGSTONE_KEYS=+2500 enter +200 9 +200 enter +300 cmd-q +500 escape"
case_ close-asks           "dialog=true edited=1 tabs=1"          "${EDIT[@]}" "LIVINGSTONE_KEYS=+2500 enter +200 9 +200 enter +300 cmd-w"
case_ close-asks-typing    "dialog=true edited=1 tabs=1"          "${EDIT[@]}" "LIVINGSTONE_KEYS=+2500 enter +200 9 +200 cmd-w"
case_ close-return-saves   "tabs=0"                               LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=10:3 "LIVINGSTONE_KEYS=+2500 enter +200 9 +200 enter +300 cmd-w +500 enter +500"
case_ close-refused        "tabs=1 failed=true row=11"            LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=11:3 "LIVINGSTONE_KEYS=+2500 cmd-backspace +300 cmd-w +500 enter +500"
case_ save-refused         "failed=true row=3"                    LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=0:3 "LIVINGSTONE_KEYS=+2500 down +100 down +100 down +200 cmd-backspace +200 up +100 up +300 cmd-s +500"
case_ save-refused-undo    "failed=false edited=0"                LIVINGSTONE_OPEN=orders LIVINGSTONE_CLICK=3:3 "LIVINGSTONE_KEYS=+2500 cmd-backspace +300 cmd-s +500 cmd-z"
case_ close-open-tx-asks   "dialog=true tabs=1"                   "LIVINGSTONE_KEYS=+2500 cmd-t +500 b e g i n +200 cmd-enter +500 cmd-w"
case_ query-reopen         "tab=query tabs=1 focus=editor"        "LIVINGSTONE_KEYS=+2500 cmd-t +500 s e l e c t +200 cmd-w +300 cmd-shift-t"
case_ table-reopen         "tab=table:customers tabs=1"           "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-w +300 cmd-shift-t"
case_ query-keys-to-record  "tab=query focus=record"               "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 cmd-4"
case_ query-record-tab     "tab=query focus=record col=2"         "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 cmd-4 +400 shift-tab +300"
case_ record-tab           "focus=record row=1 col=4 edited=1"    "${EDIT[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 9 +300 tab +300"
case_ record-tab-replaces  "focus=grid row=1 col=3 edited=0"      "${EDIT[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 tab +300 shift-tab +300 7 +100 7 +100 . +100 5 +200 enter +300"
case_ record-tab-wraps     "focus=record row=0 col=0"             "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 tab +300 tab +300 tab +300"
case_ tab-stays-in-rows    "focus=grid row=1 record=shown"        "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 tab +300 shift-tab +300 tab +300 down"
case_ tab-stays-in-tables  "focus=tables"                         "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-1 +300 tab +300"
case_ record-tab-esc       "focus=grid row=1"                     "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-4 +400 tab +300 escape +300 down"
case_ views-from-sidebar   "focus=tables view=schema"             "${OPEN[@]}" "LIVINGSTONE_KEYS=+2500 cmd-1 +300 alt-cmd-2 +500"
case_ views-from-query     "tab=query focus=editor"               "LIVINGSTONE_KEYS=+2500 cmd-t +500 alt-cmd-2 +300"
case_ query-return-record  "tab=query focus=record"               "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 enter"
case_ query-find           "tab=query row=2 col=1"                "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 cmd-f +300 y o u n g"
case_ query-find-next      "tab=query row=7 col=1"                "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 cmd-f +300 i n e s +200 enter +200 shift-enter"
case_ query-find-esc       "tab=query focus=results row=2"        "${QUERY[@]}" "LIVINGSTONE_KEYS=+2500 cmd-t +1800 escape +300 cmd-f +300 y o u n g +200 escape"

run_case() {
    local name=$1 expect=$2; shift 2
    local dir=$WORK/$name
    mkdir -p "$dir"
    sed "s#^path = .*#path = \"$WORK/shop.sqlite\"#" demo/config.toml > "$dir/config.toml"
    local vars=()
    for a in "$@"; do
        case $a in
            PREFS=*) printf '%s' "${a#PREFS=}" > "$dir/prefs.json" ;;
            *) vars+=("$a") ;;
        esac
    done
    # The snapshot comes once the keys are done: their waits, plus time to settle.
    local wait=0 k
    for k in $(printf '%s\n' "${vars[@]}" | sed -n 's/^LIVINGSTONE_KEYS=//p'); do
        case $k in +*) wait=$((wait + ${k#+})) ;; *) wait=$((wait + 150)) ;; esac
    done
    env LIVINGSTONE_BACKGROUND=1 LIVINGSTONE_AUTOCONNECT=Shop LIVINGSTONE_TRACE=1 LIVINGSTONE_CONFIG="$dir/config.toml" \
        LIVINGSTONE_SNAP="$dir/snap.png" LIVINGSTONE_SNAP_DELAY=$((wait + 1500)) "${vars[@]}" \
        timeout 120 "$BIN" > "$dir/log" 2>&1
    local state dead missing=()
    state=$(sed -n 's/^state: //p' "$dir/log" | tail -1)
    dead=$(grep -o 'key [^:]*: handled=false' "$dir/log" | sed 's/: handled=false//; s/^key //' | tr '\n' ' ')
    for w in $expect; do
        case " $state " in *" $w "*) ;; *) missing+=("$w") ;; esac
    done
    if [ -z "$state" ]; then
        echo "FAIL $name: no state (the app didn't snap; see $dir/log)"
    elif [ -n "$dead" ] || [ ${#missing[@]} -gt 0 ]; then
        echo "FAIL $name"
        [ -n "$dead" ] && echo "     unhandled keys: $dead"
        [ ${#missing[@]} -gt 0 ] && echo "     expected ${missing[*]}" && echo "     got      $state"
    else
        echo "ok   $name"
    fi
}

# In batches of $JOBS (macOS's bash 3.2 has no `wait -n`).
names=()
running=0
for c in "${CASES[@]}"; do
    eval "set -- $c"
    [ -n "$ONLY" ] && case $1 in *"$ONLY"*) ;; *) continue ;; esac
    names+=("$1")
    run_case "$@" > "$WORK/$1.result" &
    running=$((running + 1))
    if [ $running -ge "$JOBS" ]; then wait; running=0; fi
done
wait
[ ${#names[@]} -eq 0 ] && { echo "no case matches \"$ONLY\""; exit 1; }
for n in "${names[@]}"; do cat "$WORK/$n.result"; done | tee "$WORK/all" > /dev/null
sed 's/^/  /' "$WORK/all"
fails=$(grep -c '^FAIL' "$WORK/all")
echo "$((${#names[@]} - fails)) of ${#names[@]} passed"
[ "$fails" -eq 0 ]
