--!strict

--[=[
	Config: which run Play starts, which libraries and tests it covers (nil for all), and each
	run's own settings. Throughput fires FiresPerFrame payloads a frame for Seconds per library and
	test, Rounds times, and pools the samples of all rounds. Codec reports the mean of Rounds timings
	per library and test.

	Return type: the Config table
--]=]

export type Config = {
	Run: "Throughput" | "Attack" | "Codec",
	Libraries: { string }?,
	Tests: { string }?,
	Throughput: {
		Seconds: number,
		Rounds: number,
		FiresPerFrame: number,
	},
	Codec: {
		Rounds: number,
	},
}

local Config: Config = {
	Run = "Codec",
	Libraries = nil,
	Tests = nil,
	Throughput = {
		Seconds = 1,
		Rounds = 2,
		FiresPerFrame = 250,
	},
	Codec = {
		Rounds = 9,
	},
}

return Config
