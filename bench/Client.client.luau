--!strict

--[=[
	Bench client: starts the client half of the run Config.Run names, which sends what the server
	measures. A run with no Client function, such as Serialize, has nothing to do here.
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Config = require(ReplicatedStorage.Bench.Config)
local Runs = require(ReplicatedStorage.Bench.Runs)

local Client = Runs.Load(Config.Run).Client
if Client then
	Client()
end
