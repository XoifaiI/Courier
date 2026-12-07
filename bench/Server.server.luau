--!strict

--[=[
	Bench server: starts the server half of the run Config.Run names, which measures what the client
	sends.
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Config = require(ReplicatedStorage.Bench.Config)
local Runs = require(ReplicatedStorage.Bench.Runs)

Runs.Load(Config.Run).Server()
