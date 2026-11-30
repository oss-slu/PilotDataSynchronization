// Weather with every Sample (#292).
//
// weather.h holds what can be checked without X-Plane: which X-Plane 11
// datarefs are read, in what order, and what is sent when one is missing.
// Reading the datarefs themselves is hardware-bound and checked on the lab PC.

#include "weather.h"

#include <gtest/gtest.h>

#include <cmath>
#include <cstddef>
#include <optional>
#include <string>
#include <vector>

// The order is the wire contract: the relay sends these as one WeatherSync
// entry and the logger writes them as wind_speed_ms ... rain_ratio, in this
// order. Spelled out here, from X-Plane 11.55's DataRefs.txt, rather than read
// back from the header.
static const std::vector<std::string> EXPECTED_DATAREFS = {
    // m/s, despite "kt" in the name: DataRefs.txt says the name has a bug.
    "sim/weather/wind_speed_kt",
    "sim/weather/wind_direction_degt",
    "sim/weather/visibility_reported_m",
    "sim/weather/temperature_ambient_c",
    "sim/weather/barometer_sealevel_inhg",
    // X-Plane 11 cloud datarefs are indexed by name, one per layer.
    "sim/weather/cloud_coverage[0]",
    "sim/weather/cloud_coverage[1]",
    "sim/weather/cloud_coverage[2]",
    "sim/weather/cloud_base_msl_m[0]",
    "sim/weather/cloud_base_msl_m[1]",
    "sim/weather/cloud_base_msl_m[2]",
    "sim/weather/rain_percent",
};

TEST(WeatherDatarefs, AreTheXPlane11NamesInWireOrder) {
  ASSERT_EQ(weather::FIELD_COUNT, EXPECTED_DATAREFS.size());
  ASSERT_EQ(weather::DATAREFS.size(), EXPECTED_DATAREFS.size());
  for (std::size_t i = 0; i < EXPECTED_DATAREFS.size(); ++i) {
    EXPECT_EQ(std::string(weather::DATAREFS[i]), EXPECTED_DATAREFS[i])
        << "at position " << i;
  }
}

TEST(ReadWeather, SendsEveryValueInDatarefOrder) {
  auto values =
      weather::read_all([](std::size_t index) -> std::optional<float> {
        return static_cast<float>(index) + 0.5f;
      });

  ASSERT_EQ(values.size(), weather::FIELD_COUNT);
  for (std::size_t i = 0; i < values.size(); ++i) {
    EXPECT_FLOAT_EQ(values[i], static_cast<float>(i) + 0.5f)
        << "at position " << i;
  }
}

TEST(ReadWeather, AsksForEachDatarefOnce) {
  std::vector<std::size_t> asked;
  weather::read_all([&asked](std::size_t index) -> std::optional<float> {
    asked.push_back(index);
    return 1.0f;
  });

  ASSERT_EQ(asked.size(), weather::FIELD_COUNT);
  for (std::size_t i = 0; i < asked.size(); ++i) {
    EXPECT_EQ(asked[i], i);
  }
}

// Calm wind and 0 °C are real weather, so a value of 0 must arrive as 0.
TEST(ReadWeather, AZeroValueIsSentAsZero) {
  auto values = weather::read_all(
      [](std::size_t) -> std::optional<float> { return 0.0f; });

  for (std::size_t i = 0; i < values.size(); ++i) {
    EXPECT_FALSE(std::isnan(values[i])) << "at position " << i;
    EXPECT_EQ(values[i], 0.0f) << "at position " << i;
  }
}

// #185: a dataref X-Plane did not find must not look like a value. For
// weather 0 is a real value, so a missing one is sent as NaN instead.
TEST(ReadWeather, AMissingDatarefIsSentAsNaNNotZero) {
  const std::size_t missing = 3; // temperature
  auto values =
      weather::read_all([](std::size_t index) -> std::optional<float> {
        if (index == missing) {
          return std::nullopt;
        }
        return 7.0f;
      });

  EXPECT_TRUE(std::isnan(values[missing]));
  for (std::size_t i = 0; i < values.size(); ++i) {
    if (i != missing) {
      EXPECT_FLOAT_EQ(values[i], 7.0f) << "at position " << i;
    }
  }
}

TEST(ReadWeather, NoDatarefsFoundIsAllNaN) {
  auto values = weather::read_all(
      [](std::size_t) -> std::optional<float> { return std::nullopt; });

  for (std::size_t i = 0; i < values.size(); ++i) {
    EXPECT_TRUE(std::isnan(values[i])) << "at position " << i;
  }
}
