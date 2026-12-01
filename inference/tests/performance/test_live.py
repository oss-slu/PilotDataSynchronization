import math
from datetime import datetime, timedelta, timezone

import pytest

from pilot_inference.capture.data_logger import WEATHER_FIELDS
from pilot_inference.performance.features import METRICS
from pilot_inference.performance.live import (
    LIVE_CSV_FIELDS,
    MAX_SAMPLE_GAP_SECONDS,
    Instruction,
    LiveFlight,
    ProposedInstruction,
    load_brief,
)

T0 = datetime(2026, 10, 26, 15, 0, tzinfo=timezone.utc)
HOLD = {"altitude": 3000.0, "heading": 270.0, "vertical_speed": 0.0, "airspeed": 100.0}


def at(seconds: float) -> datetime:
    return T0 + timedelta(seconds=seconds)


def sample(**overrides) -> dict:
    values = {
        "altitude": 3010.0,
        "heading": 268.0,
        "vertical_speed": 20.0,
        "velocity": 98.0,
        "roll": 0.0,
        "pitch": 0.0,
        "yaw": 268.0,
        "g_force": 1.0,
    }
    values.update(overrides)
    return values


def two_holds(settle: float = 10.0) -> LiveFlight:
    brief = [Instruction("hold 270", dict(HOLD)), Instruction("turn 360", dict(HOLD, heading=360.0))]
    return LiveFlight(brief, "p1", "f1", settle=timedelta(seconds=settle))


def write_brief(tmp_path, text: str):
    path = tmp_path / "brief.csv"
    path.write_text(text, encoding="utf-8")
    return path


def test_brief_keeps_order_and_targets(tmp_path):
    path = write_brief(
        tmp_path,
        "instruction,heading,altitude,airspeed,vertical_speed\n"
        '"Fly heading 270, 3000 ft",270,3000,100,0\n'
        "Turn 360,360,3000,100,0\n",
    )
    brief = load_brief(path)
    assert [i.text for i in brief] == ["Fly heading 270, 3000 ft", "Turn 360"]
    assert brief[1].targets == dict(HOLD, heading=360.0)


def test_brief_missing_a_factor_is_refused(tmp_path):
    path = write_brief(tmp_path, "instruction,heading,altitude,airspeed\nhold,270,3000,100\n")
    with pytest.raises(ValueError, match="vertical_speed"):
        load_brief(path)


def test_a_blank_target_is_left_to_carry_over(tmp_path):
    path = write_brief(
        tmp_path,
        "instruction,heading,altitude,airspeed,vertical_speed\nhold,270,3000,100,0\nturn,360,,,\n",
    )
    assert load_brief(path)[1].targets == {"heading": 360.0}


def test_the_first_instruction_must_set_every_target(tmp_path):
    path = write_brief(
        tmp_path,
        "instruction,heading,altitude,airspeed,vertical_speed\nhold,270,,100,0\nturn,360,,,\n",
    )
    with pytest.raises(ValueError, match="instruction 1 has no target for altitude"):
        load_brief(path)


def test_nothing_is_scored_before_the_first_instruction():
    flight = two_holds()
    row = flight.add_sample(sample(), at(0))
    assert all(math.isnan(row[f"target_{m}"]) for m in METRICS)
    assert flight.pilot_features() is None


def test_targets_are_blank_while_settling_then_set():
    flight = two_holds(settle=10)
    flight.instruct(at(0))
    settling = flight.add_sample(sample(), at(9.9))
    scored = flight.add_sample(sample(), at(10))
    assert math.isnan(settling["target_heading"])
    assert scored["target_heading"] == 270.0
    assert scored["target_altitude"] == 3000.0


def test_an_exhausted_brief_keeps_the_last_instruction():
    flight = two_holds(settle=0)
    flight.instruct(at(0))
    flight.instruct(at(5))
    assert flight.instruct(at(10)) is None
    assert flight.given == 2
    assert flight.targets_at(at(11))["heading"] == 360.0


def test_scored_time_follows_the_samples():
    flight = two_holds(settle=0)
    flight.instruct(at(0))
    for i in range(41):
        flight.add_sample(sample(), at(i * 0.05))
    assert flight.scored_seconds == pytest.approx(2.0)


def test_a_stall_counts_as_at_most_one_gap():
    flight = two_holds(settle=0)
    flight.instruct(at(0))
    flight.add_sample(sample(), at(0))
    flight.add_sample(sample(), at(30))
    assert flight.scored_seconds == pytest.approx(MAX_SAMPLE_GAP_SECONDS)


def test_settling_after_a_new_instruction_is_not_scored_time():
    flight = two_holds(settle=10)
    flight.instruct(at(0))
    flight.add_sample(sample(), at(10))
    flight.add_sample(sample(), at(10.5))
    flight.instruct(at(11))
    flight.add_sample(sample(), at(15))  # heading settling, altitude still scored
    flight.add_sample(sample(), at(21))  # first scored heading of the new hold
    flight.add_sample(sample(), at(21.5))
    assert flight.scored_seconds_by_factor["heading"] == pytest.approx(1.0)
    # Altitude never settled: 0.5 s, two stalls of at most a second each, then 0.5 s.
    assert flight.scored_seconds_by_factor["altitude"] == pytest.approx(3.0)
    # A group waits on the least-scored factor.
    assert flight.scored_seconds == pytest.approx(1.0)


def test_features_score_each_sample_against_its_own_instruction():
    flight = two_holds(settle=0)
    flight.instruct(at(0))
    flight.add_sample(sample(heading=272.0), at(0))
    flight.add_sample(sample(heading=272.0), at(0.05))
    flight.instruct(at(1))
    # 2 deg past north is 2 deg off 360, not 358.
    flight.add_sample(sample(heading=2.0), at(1))
    flight.add_sample(sample(heading=2.0), at(1.05))
    pilots = flight.pilot_features()
    assert pilots["pilot_id"].tolist() == ["p1"]
    assert pilots["heading_bias"].iloc[0] == pytest.approx(2.0)
    assert pilots["heading_std"].iloc[0] == pytest.approx(0.0)
    assert pilots["altitude_abs_bias"].iloc[0] == pytest.approx(10.0)


def test_a_sample_handled_after_an_instruction_keeps_the_one_it_arrived_under():
    flight = two_holds(settle=0)
    flight.instruct(at(0))
    flight.add_sample(sample(), at(4.95))
    flight.instruct(at(10))
    # Arrived at 5 s, before the turn to 360, but handled after it.
    row = flight.add_sample(sample(), at(5))
    assert row["target_heading"] == 270.0
    assert flight.scored_seconds == pytest.approx(0.05)


def hold_then_turn(settle: float = 10.0) -> LiveFlight:
    """A level hold on 270, then a turn to 360 that names only the heading."""
    brief = [Instruction("hold 270", dict(HOLD)), Instruction("turn 360", {"heading": 360.0})]
    return LiveFlight(brief, "p1", "f1", settle=timedelta(seconds=settle))


def test_targets_an_instruction_does_not_name_carry_over():
    flight = hold_then_turn(settle=0)
    flight.instruct(at(0))
    flight.instruct(at(5))
    assert flight.targets_at(at(6)) == dict(HOLD, heading=360.0)


def test_only_the_targets_an_instruction_changes_settle():
    flight = hold_then_turn(settle=10)
    flight.instruct(at(0))
    flight.instruct(at(20))
    during_turn = flight.targets_at(at(25))
    assert math.isnan(during_turn["heading"])
    assert during_turn["altitude"] == 3000.0
    assert flight.targets_at(at(30))["heading"] == 360.0


def test_a_target_restated_at_the_same_value_does_not_settle():
    flight = two_holds(settle=10)
    flight.instruct(at(0))
    # The turn to 360 restates 3000 ft, 100 kts and level flight.
    flight.instruct(at(20))
    during_turn = flight.targets_at(at(25))
    assert math.isnan(during_turn["heading"])
    assert during_turn["altitude"] == 3000.0


def test_settling_says_how_long_each_factor_has_left():
    flight = hold_then_turn(settle=10)
    flight.instruct(at(0))
    # The turn comes before the first settle window ends: only heading restarts.
    flight.instruct(at(4))
    left = flight.settling(at(4))
    assert left["heading"] == pytest.approx(10.0)
    assert left["altitude"] == pytest.approx(6.0)
    assert flight.settling(at(12)) == {"heading": pytest.approx(2.0)}


def test_north_restated_as_0_after_360_does_not_settle():
    brief = [Instruction("hold 360", dict(HOLD, heading=360.0)), Instruction("heading 0", {"heading": 0.0})]
    flight = LiveFlight(brief, "p1", "f1", settle=timedelta(seconds=10))
    flight.instruct(at(0))
    flight.instruct(at(20))
    assert flight.settling(at(21)) == {}


def test_an_infinite_target_is_refused(tmp_path):
    path = write_brief(
        tmp_path,
        "instruction,heading,altitude,airspeed,vertical_speed\nhold,270,3000,100,0\nclimb,,inf,,\n",
    )
    with pytest.raises(ValueError, match="instruction 2 .*altitude"):
        load_brief(path)


def test_a_snapshot_does_not_move_as_the_flight_goes_on():
    flight = two_holds(settle=0)
    flight.instruct(at(0))
    flight.add_sample(sample(altitude=3010.0), at(0))
    flight.add_sample(sample(altitude=3010.0), at(0.05))
    snapshot = flight.snapshot()

    flight.instruct(at(1))
    flight.add_sample(sample(altitude=3100.0), at(1))
    flight.add_sample(sample(altitude=3100.0), at(1.05))

    assert snapshot.given == 1
    assert snapshot.pilot_features()["altitude_bias"].iloc[0] == pytest.approx(10.0)
    assert snapshot.scored_seconds_by_factor["altitude"] == pytest.approx(0.05)


# --- Weather (#292) ------------------------------------------------------------


def test_the_live_csv_has_the_loggers_weather_columns():
    assert all(column in LIVE_CSV_FIELDS for column in WEATHER_FIELDS)


def test_a_sample_keeps_its_weather_in_the_saved_row():
    flight = two_holds()
    weather = {column: float(i) for i, column in enumerate(WEATHER_FIELDS)}

    row = flight.add_sample(sample(**weather), at(0))

    assert {column: row[column] for column in WEATHER_FIELDS} == weather


def test_a_sample_without_weather_saves_it_as_missing():
    """An older plugin sends none; the live CSV writes NaN as a blank cell."""
    flight = two_holds()

    row = flight.add_sample(sample(), at(0))

    assert all(math.isnan(row[column]) for column in WEATHER_FIELDS), row


# --- Callouts (#294) ----------------------------------------------------------
#
# A Callout becomes a Proposed Instruction, checked against the Brief's next
# Instruction, and the Instructor confirms or dismisses it. Confirmed, it is
# given at the moment the Callout was spoken. Terms: GLOSSARY.md.


def briefed(settle: float = 10.0) -> tuple[list[Instruction], LiveFlight]:
    brief = [
        Instruction("Fly heading 270, maintain 3000, 100 knots", dict(HOLD)),
        Instruction("Climb and maintain 4000, reduce speed to 90", {"altitude": 4000.0, "airspeed": 90.0}),
        Instruction("Turn right heading 360", {"heading": 360.0}),
    ]
    return brief, LiveFlight(brief, "p1", "f1", settle=timedelta(seconds=settle))


def test_a_callout_matching_the_next_instruction_proposes_it():
    brief, flight = briefed()
    flight.instruct(at(0))

    proposal = flight.propose("climb and maintain four thousand", at(20))

    assert isinstance(proposal, ProposedInstruction)
    assert proposal.callout == "climb and maintain four thousand"
    assert proposal.at == at(20)
    assert proposal.named == {"altitude": 4000.0}
    assert proposal.matches is True
    assert proposal.instruction == brief[1]
    assert proposal.can_confirm is True
    assert flight.pending == proposal
    assert flight.given == 1, "proposing gives nothing"


def test_a_matching_callout_takes_the_targets_it_does_not_name_from_the_brief_step():
    _, flight = briefed()
    flight.instruct(at(0))
    flight.propose("climb and maintain four thousand", at(20))

    flight.confirm()

    # The Brief step also slows to 90 knots, which the Callout did not say.
    assert flight.current_targets == dict(HOLD, altitude=4000.0, airspeed=90.0)
    assert flight.current_callout == "climb and maintain four thousand"
    assert flight.current_off_brief is False


def test_a_heading_matches_round_the_compass():
    brief = [Instruction("hold", dict(HOLD)), Instruction("north", {"heading": 0.0})]
    flight = LiveFlight(brief, "p1", "f1")
    flight.instruct(at(0))

    assert flight.propose("turn right heading three six zero", at(20)).matches is True


def test_a_confirmed_callout_is_given_when_it_was_spoken_not_when_confirmed():
    _, flight = briefed(settle=10.0)
    flight.instruct(at(0))
    flight.propose("climb and maintain four thousand", at(20))

    given = flight.confirm()

    assert given is not None and given.text == "Climb and maintain 4000, reduce speed to 90"
    assert flight.given == 2
    # Before the Callout: the old altitude. From it: settling, for 10 s from the words.
    assert flight.targets_at(at(19))["altitude"] == 3000.0
    assert math.isnan(flight.targets_at(at(21))["altitude"])
    assert flight.targets_at(at(31))["altitude"] == 4000.0
    assert flight.settling(at(25)) == {"altitude": 5.0, "airspeed": 5.0}


def test_a_callout_that_does_not_match_proposes_an_off_brief_instruction():
    _, flight = briefed()
    flight.instruct(at(0))

    proposal = flight.propose("turn left heading two five zero", at(20))

    assert proposal.matches is False
    assert proposal.named == {"heading": 250.0}
    assert proposal.instruction == Instruction("turn left heading two five zero", {"heading": 250.0})
    assert proposal.can_confirm is True


def test_an_off_brief_instruction_takes_the_next_steps_place_and_carries_over():
    brief, flight = briefed(settle=10.0)
    flight.instruct(at(0))
    flight.propose("turn left heading two five zero", at(20))

    flight.confirm()

    # Unnamed Targets carry over from the Instruction before, not from the skipped climb.
    assert flight.current_targets == dict(HOLD, heading=250.0)
    assert flight.current_off_brief is True
    assert flight.current_callout == "turn left heading two five zero"
    assert flight.settling(at(25)) == {"heading": 5.0}
    assert flight.given == 2
    # The climb was used up: the Brief moves on to the turn.
    assert flight.instruct(at(60)) == brief[2]


def test_the_first_instruction_cannot_be_off_brief():
    _, flight = briefed()

    proposal = flight.propose("turn left heading two five zero", at(0))

    assert proposal.matches is False
    assert proposal.can_confirm is False
    assert flight.confirm() is None
    assert flight.given == 0


def test_a_first_callout_matching_the_brief_sets_every_target_from_it():
    brief, flight = briefed()

    proposal = flight.propose("fly heading two seven zero, maintain three thousand", at(0))
    assert proposal.matches is True

    flight.confirm()
    assert flight.current == brief[0]
    assert flight.current_targets == HOLD


def test_a_new_callout_replaces_the_one_waiting():
    _, flight = briefed()
    flight.instruct(at(0))
    flight.propose("turn left heading two five zero", at(20))

    newer = flight.propose("climb and maintain four thousand", at(25))
    assert flight.pending == newer

    flight.confirm()
    assert flight.current_off_brief is False
    assert flight.current_targets["altitude"] == 4000.0
    assert flight.current_targets["heading"] == 270.0


def test_dismissing_changes_nothing():
    _, flight = briefed()
    flight.instruct(at(0))
    flight.propose("climb and maintain four thousand", at(20))

    flight.dismiss()

    assert flight.pending is None
    assert flight.confirm() is None
    assert flight.given == 1
    assert flight.current_targets == HOLD


def test_a_callout_naming_no_target_proposes_nothing():
    _, flight = briefed()
    flight.instruct(at(0))

    assert flight.propose("roger", at(20)) is None
    assert flight.pending is None


def test_once_the_brief_is_used_up_a_callout_is_off_brief():
    _, flight = briefed()
    for seconds in (0, 20, 40):
        flight.instruct(at(seconds))

    proposal = flight.propose("turn right heading zero niner zero", at(60))

    assert proposal.matches is False
    assert proposal.can_confirm is True
    flight.confirm()
    assert flight.given == 4
    assert flight.current_targets["heading"] == 90.0


def test_the_button_gives_the_brief_step_with_no_callout():
    _, flight = briefed()
    flight.instruct(at(0))

    assert flight.current_callout is None
    assert flight.current_off_brief is False


def test_a_logged_off_brief_instruction_is_given_again_as_it_was():
    """How a restarted sidecar replays an Off-Brief Instruction from its log."""
    brief, flight = briefed(settle=10.0)
    flight.instruct(at(0))
    logged = Instruction("turn left heading 250", dict(HOLD, heading=250.0))

    flight.instruct_off_brief(logged, at(20), callout="turn left heading two five zero")

    assert flight.given == 2
    assert flight.current_targets == dict(HOLD, heading=250.0)
    assert flight.current_off_brief is True
    assert flight.current_callout == "turn left heading two five zero"
    assert flight.settling(at(25)) == {"heading": 5.0}
    assert flight.instruct(at(60)) == brief[2]


def test_a_callout_started_before_the_last_instruction_is_given_after_it():
    """Typing began, then Give instruction was pressed, then the Callout was confirmed."""
    _, flight = briefed(settle=10.0)
    flight.instruct(at(0))
    flight.instruct(at(25))
    flight.propose("turn left heading two five zero", at(20))

    flight.confirm()

    # Given no earlier than the Instruction already in force: from 25 s, not 20 s,
    # so heading settles until 35 s alongside the climb's altitude and airspeed.
    assert flight.targets_at(at(22))["heading"] == 270.0
    assert flight.settling(at(30)) == {"altitude": 5.0, "heading": 5.0, "airspeed": 5.0}
    assert flight.current_off_brief is True
