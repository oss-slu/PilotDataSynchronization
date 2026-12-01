"""
Reading a Callout's Targets (#294). Terms: GLOSSARY.md, Callout.

parse_callout gives the Targets a Callout names, or None when it names none it
understands. Checking them against the Brief is LiveFlight's job, not this one.
"""

import pytest

from pilot_inference.performance.callouts import parse_callout


@pytest.mark.parametrize(
    "callout, heading",
    [
        ("turn right heading three six zero", 360.0),
        ("turn left heading two seven zero", 270.0),
        ("fly heading two one zero", 210.0),
        ("heading zero niner zero", 90.0),
        ("fly heading 270", 270.0),
        ("Turn Right Heading 360.", 360.0),
        ("turn left heading zero zero five", 5.0),
    ],
)
def test_a_heading_is_read_digit_by_digit_or_as_a_number(callout, heading):
    assert parse_callout(callout) == {"heading": heading}


@pytest.mark.parametrize(
    "callout, altitude",
    [
        ("climb and maintain three thousand", 3000.0),
        ("descend and maintain two thousand five hundred", 2500.0),
        ("maintain four thousand feet", 4000.0),
        ("climb and maintain eleven thousand", 11000.0),
        ("descend and maintain 2500", 2500.0),
        ("climb and maintain 4,000 feet", 4000.0),
    ],
)
def test_an_altitude_is_read_in_thousands_and_hundreds_or_as_a_number(callout, altitude):
    assert parse_callout(callout) == {"altitude": altitude}


@pytest.mark.parametrize(
    "callout, airspeed",
    [
        ("maintain one hundred knots", 100.0),
        ("reduce speed to ninety", 90.0),
        ("increase speed to one one zero", 110.0),
        ("maintain 100 knots", 100.0),
        ("reduce speed to eighty five knots", 85.0),
    ],
)
def test_an_airspeed_is_read_with_knots_or_after_speed(callout, airspeed):
    assert parse_callout(callout) == {"airspeed": airspeed}


def test_a_bare_maintain_is_an_altitude_not_a_speed():
    """ATC's 'maintain' with no unit is an altitude; a speed says 'knots' or 'speed'."""
    assert parse_callout("maintain three thousand") == {"altitude": 3000.0}


def test_one_callout_can_name_several_targets():
    assert parse_callout("turn left heading two five zero, climb and maintain four thousand") == {
        "heading": 250.0,
        "altitude": 4000.0,
    }
    assert parse_callout(
        "fly heading three six zero, descend and maintain two thousand, reduce speed to ninety"
    ) == {"heading": 360.0, "altitude": 2000.0, "airspeed": 90.0}


@pytest.mark.parametrize(
    "callout",
    [
        "",
        "roger",
        "say again",
        "contact departure",
        # Vertical rate is out of scope: vertical-speed Targets come from the Brief.
        "climb at five hundred feet per minute",
        "expedite climb",
        # Out of range.
        "turn right heading four zero zero",
        # A heading with too few digits is not a heading ATC would give.
        "turn right heading three six",
    ],
)
def test_a_callout_naming_no_target_is_not_understood(callout):
    assert parse_callout(callout) is None


def test_two_different_values_for_one_target_are_not_understood():
    assert parse_callout("turn right heading two seven zero, heading three six zero") is None


def test_the_same_value_said_twice_is_one_target():
    assert parse_callout("heading two seven zero, I say again, heading two seven zero") == {
        "heading": 270.0
    }


def test_a_vertical_rate_alongside_a_target_is_left_out():
    assert parse_callout("climb and maintain four thousand, climb at one thousand feet per minute") == {
        "altitude": 4000.0
    }


def test_a_bare_maintain_too_low_for_an_altitude_is_not_understood():
    """'maintain one hundred' with no unit could be 100 knots or 100 feet: ask again."""
    assert parse_callout("maintain one hundred") is None
    assert parse_callout("maintain one hundred knots") == {"airspeed": 100.0}
    assert parse_callout("maintain one thousand") == {"altitude": 1000.0}
