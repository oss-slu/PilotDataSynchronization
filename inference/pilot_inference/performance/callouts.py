"""
Reading the Targets a Callout names (#294). Terms: GLOSSARY.md, Callout.

parse_callout turns what the Instructor said ("turn right heading three six
zero") into the Targets it names. Whether they match the Brief is LiveFlight's
job; this only reads words. Vertical rate is not read: vertical-speed Targets
keep coming from the Brief.
"""

from __future__ import annotations

import re

# Spoken digits, one at a time, as in "two seven zero" or "niner".
_DIGITS = {
    "zero": 0, "oh": 0, "one": 1, "two": 2, "three": 3, "tree": 3, "four": 4, "five": 5,
    "fife": 5, "six": 6, "seven": 7, "eight": 8, "nine": 9, "niner": 9,
}  # fmt: skip
_TEENS = {
    "ten": 10, "eleven": 11, "twelve": 12, "thirteen": 13, "fourteen": 14, "fifteen": 15,
    "sixteen": 16, "seventeen": 17, "eighteen": 18, "nineteen": 19,
}  # fmt: skip
_TENS = {
    "twenty": 20, "thirty": 30, "forty": 40, "fifty": 50, "sixty": 60, "seventy": 70,
    "eighty": 80, "ninety": 90,
}  # fmt: skip
_NUMBER_WORDS = {*_DIGITS, *_TEENS, *_TENS, "hundred", "thousand"}

_FILLER = {"to", "is", "the"}
_KNOTS = {"knot", "knots", "kt", "kts"}
_FEET = {"foot", "feet", "ft"}
_MAX_HEADING = 360
# "maintain" alone names an altitude only from here up; below it could be knots.
_MIN_BARE_ALTITUDE = 1000

_TOKEN = re.compile(r"\d+|[a-z]+|[,.;]")


def _tokens(text: str) -> list[str]:
    # "4,000" is one number; any other comma ends a phrase.
    text = re.sub(r"(?<=\d),(?=\d{3}\b)", "", text.lower())
    return _TOKEN.findall(text)


def _is_number(token: str) -> bool:
    return token.isdigit() or token in _NUMBER_WORDS


def _value(run: list[str]) -> tuple[int, int | None] | None:
    """
    A run of number tokens as (value, how many digits were spoken one by one),
    or None if the words are not a number. The count is None for a number
    said whole ("three thousand", "eighty five") or written as digits.
    """
    if len(run) == 1 and run[0].isdigit():
        return int(run[0]), None
    if any(token.isdigit() for token in run):
        return None
    if all(token in _DIGITS for token in run):
        return int("".join(str(_DIGITS[token]) for token in run)), len(run)
    # Whole numbers: thousands and hundreds of a tens-and-units part, "eleven thousand".
    total = 0
    below_thousand = 0
    part = 0  # the tens and units said since the last "hundred" or "thousand"
    for token in run:
        if token in _TEENS:
            if part:
                return None
            part = _TEENS[token]
        elif token in _TENS:
            if part:
                return None
            part = _TENS[token]
        elif token in _DIGITS:
            if part and part % 10 == 0 and part >= 20:
                part += _DIGITS[token]
            elif part:
                return None
            else:
                part = _DIGITS[token]
        elif token == "hundred":
            if not 1 <= part <= 9:
                return None
            below_thousand += part * 100
            part = 0
        else:  # thousand
            if not (part or below_thousand) or total:
                return None
            total = (below_thousand + part) * 1000
            below_thousand = part = 0
    return total + below_thousand + part, None


def _heading(read: tuple[int, int | None]) -> float | None:
    """A heading is spoken as exactly three digits, or given as a number, 0 to 360."""
    value, spoken_digits = read
    if spoken_digits is not None and spoken_digits != 3:
        return None
    return float(value) if value <= _MAX_HEADING else None


def parse_callout(text: str) -> dict[str, float] | None:
    """
    The Targets a Callout names, keyed by METRICS name, or None when it names
    none it understands (or names two values for one).

    Each number is read by the word before it and the unit after it: after
    "heading" it is a heading; "knots", or after "speed", an airspeed; after
    "maintain" or "altitude", or with "feet", an altitude. A number with "per
    minute" is a vertical rate and is left out, as is any number it does not
    place, like a frequency.
    """
    tokens = _tokens(text)
    named: dict[str, float] = {}
    index = 0
    while index < len(tokens):
        if not _is_number(tokens[index]):
            index += 1
            continue
        end = index
        while end < len(tokens) and _is_number(tokens[end]):
            end += 1
        run, after = tokens[index:end], tokens[end : end + 2]
        before = index - 1
        while before >= 0 and tokens[before] in _FILLER:
            before -= 1
        word = tokens[before] if before >= 0 else ""
        index = end

        read = _value(run)
        if read is None:
            continue
        unit = after[0] if after else ""
        if (unit in _FEET and after[1:] == ["per"]) or unit in ("per", "fpm"):
            continue
        if word == "heading":
            metric, value = "heading", _heading(read)
        elif unit in _KNOTS or word == "speed":
            metric, value = "airspeed", float(read[0])
        elif word in ("maintain", "altitude") or unit in _FEET:
            # Bare "maintain 100" could be feet or knots: not understood, ask again.
            if word == "maintain" and unit not in _FEET and read[0] < _MIN_BARE_ALTITUDE:
                return None
            metric, value = "altitude", float(read[0])
        else:
            continue
        if value is None:
            continue
        if named.setdefault(metric, value) != value:
            return None
    return named or None
