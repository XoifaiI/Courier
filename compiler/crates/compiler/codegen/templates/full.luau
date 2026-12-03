local function Full(Stream: Stream, Bits: number, Bytes: number)
	if not IsEmpty(Stream) then
		local Handler = OnFull
		if Handler == nil then
			error(`Courier: a stream of {buffer.len(Stream) - HEADER - 4} bytes is full and no full handler is set, so the message is dropped; call SetOnFull or make the stream larger`, SENDER)
		end
		Handler(Stream)
		if Fits(Stream, Bits, Bytes) then
			return
		end
	end
	error(`Courier: a message of {Bits} bits and {Bytes} bytes cannot fit a stream of {buffer.len(Stream) - HEADER - 4} bytes even when empty, so it is dropped`, SENDER)
end
