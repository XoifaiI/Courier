local function Overflow(Stream: Stream, Writer: (Stream, ...any) -> (), ...: any)
	if debug.info(3, "f") == Overflow then
		error(CannotFitMessage(Stream, "a message"), SENDER + 2)
	end
	if IsEmpty(Stream) then
		error(CannotFitMessage(Stream, "a message"), SENDER)
	end
	local Handler = OnFull
	if Handler == nil then
		error(StreamFullMessage(Stream), SENDER)
	end
	Handler(Stream)
	Writer(Stream, ...)
end
