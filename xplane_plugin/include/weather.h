// Weather with every Sample (#292).
//
// Kept free of the X-Plane SDK so it builds and is tested without X-Plane. The
// plugin turns each name below into an XPLMDataRef and supplies the reader.

#pragma once

#include <array>
#include <cstddef>
#include <limits>
#include <optional>

namespace weather {

inline constexpr std::size_t FIELD_COUNT = 12;

// The X-Plane 11 datarefs read for Weather, in the order they are sent. The
// order is the wire contract, repeated in three places that must match:
//  - relay/src/update.rs: WEATHER_XML_FIELDS, the iMotions.xml field ids; the
//    relay sends the values as one WeatherSync entry.
//  - inference/pilot_inference/capture/data_logger.py: WEATHER_FIELDS, the CSV
//    columns wind_speed_ms ... rain_ratio.
//
// X-Plane 11's cloud datarefs are indexed by name, one dataref per layer. Its
// docs don't say which index is the lowest layer, so layers 0..2 are sent as
// X-Plane numbers them.
inline constexpr std::array<const char *, FIELD_COUNT> DATAREFS = {
    // Wind speed, metres per second. The name says "kt", but X-Plane 11's
    // DataRefs.txt says the dataref name has a bug and the unit is m/s.
    "sim/weather/wind_speed_kt",
    // Wind direction, degrees true: the direction the wind blows FROM,
    // effective at the aircraft.
    "sim/weather/wind_direction_degt",
    // Visibility, metres (reported).
    "sim/weather/visibility_reported_m",
    // Ambient temperature, degrees C, at the aircraft's altitude.
    "sim/weather/temperature_ambient_c",
    // Barometric pressure at sea level, inHg.
    "sim/weather/barometer_sealevel_inhg",
    // Cloud coverage per layer, 0..4: 0 clear, 1 few, 2 scattered, 3 broken,
    // 4 overcast.
    "sim/weather/cloud_coverage[0]",
    "sim/weather/cloud_coverage[1]",
    "sim/weather/cloud_coverage[2]",
    // Cloud base per layer, metres MSL.
    "sim/weather/cloud_base_msl_m[0]",
    "sim/weather/cloud_base_msl_m[1]",
    "sim/weather/cloud_base_msl_m[2]",
    // Rain, ratio 0..1.
    "sim/weather/rain_percent",
};

// Read every weather value, once each and in DATAREFS order. `read(i)` returns
// the value of DATAREFS[i], or std::nullopt when that dataref was not found.
// A missing one is sent as NaN, never 0: 0 is real weather (calm wind, 0 C), so
// a 0 standing in for "missing" would look like a real value (#185).
template <typename Read>
std::array<float, FIELD_COUNT> read_all(Read read) {
  std::array<float, FIELD_COUNT> values{};
  for (std::size_t i = 0; i < FIELD_COUNT; ++i) {
    std::optional<float> value = read(i);
    values[i] = value.has_value() ? *value
                                  : std::numeric_limits<float>::quiet_NaN();
  }
  return values;
}

} // namespace weather
