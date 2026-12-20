--!strict

--[=[
	Ion: the 100 events of Tests through OpenLuau/Ion v0.2 (pure-Luau runtime), for the Benchmark
	and Attack runs. Uses Ion.soaColumns for @soa lists so Form has Columns set, and u16 indices in
	Tests.Parts for the 5 BasePart events.

	Return type: the Ion Library
--]=]

local IonSchema = require("./IonSchema")

local Ion = require("../Vendor/ion") :: any

return IonSchema.BuildLibrary(Ion, "Ion", "Bench", nil)
