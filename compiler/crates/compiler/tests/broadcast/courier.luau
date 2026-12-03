--!nocheck
-- A stand-in for the Courier runtime, with what an API module reads when it loads: the side,
-- the players' streams, and Event and Bind. Bind keeps the codec so a test can make and finish
-- streams; the test fills the player tables itself.

local Courier = {
	IsServer = true,
	PlayerStreams = {},
	PlayerList = {},
	StreamList = {},
	ClientStreams = {},
	Codec = nil,
}

function Courier.Event(Name: string, Handler: any)
	return { Name = Name, Handler = Handler }
end

function Courier.Bind(Codec: any)
	Courier.Codec = Codec
end

return Courier
