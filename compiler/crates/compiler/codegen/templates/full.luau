local function Full(Stream: Stream, Bits: number, Bytes: number)
	if not IsEmpty(Stream) then
		local Handler = OnFull
		if Handler == nil then
			error(StreamFullMessage(Stream), SENDER)
		end
		Handler(Stream)
		if Fits(Stream, Bits, Bytes) then
			return
		end
	end
	error(CannotFitMessage(Stream, `a message of {Bits} bits and {Bytes} bytes`), SENDER)
end
