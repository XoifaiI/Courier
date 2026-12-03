local function Overflow(Stream: Stream, Writer: any, ...: any)
	if debug.info(3, "f") == Overflow then
		error(`Courier: a message cannot fit a stream of {buffer.len(Stream) - HEADER - 4} bytes even when empty, so it is dropped`, SENDER + 2)
	end
	if IsEmpty(Stream) then
		error(`Courier: a message cannot fit a stream of {buffer.len(Stream) - HEADER - 4} bytes even when empty, so it is dropped`, SENDER)
	end
	local Handler = OnFull
	if Handler == nil then
		error(`Courier: a stream of {buffer.len(Stream) - HEADER - 4} bytes is full and no full handler is set, so the message is dropped; call SetOnFull or make the stream larger`, SENDER)
	end
	Handler(Stream)
	Writer(Stream, ...)
end
