--!strict

--[=[
	IonAOT: the 100 events of Tests through OpenLuau/Ion v0.2 with its AOT-compiled bindings
	module (produced by Ion's tools/generator.luau on IonSchema; 49/111 codecs compile to native
	AOT bindings and the remaining codecs fall back to Ion's runtime). Uses Ion.soaColumns for
	@soa lists so Form has Columns set, and u16 indices in Tests.Parts for the 5 BasePart events.

	Return type: the IonAOT Library
--]=]

local IonSchema = require("./IonSchema")

local Ion = require("../Vendor/ionaot") :: any
local Compiled = require("../Vendor/ionaot/Compiled") :: any

return IonSchema.BuildLibrary(Ion, "IonAOT", "BenchAOT", Compiled)
