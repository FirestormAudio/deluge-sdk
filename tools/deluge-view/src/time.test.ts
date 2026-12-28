import { duration, seconds } from "./time";

test("device time reads in seconds to the microsecond", () => {
  expect(seconds(12_345_678_901)).toBe("12.345679");
  expect(seconds(0)).toBe("0.000000");
});

test("a duration reads in the unit that keeps it short", () => {
  expect(duration(850)).toBe("850 ns");
  expect(duration(12_300)).toBe("12.3 µs");
  expect(duration(4_560_000)).toBe("4.56 ms");
  expect(duration(2_500_000_000)).toBe("2.50 s");
});
