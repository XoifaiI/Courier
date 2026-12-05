local function Full(Stream: Stream, Lead: number, Rest: number, Aligned: boolean, Bytes: number)
	if not IsEmpty(Stream) then
		local Handler = OnFull
		if Handler == nil then
			error(StreamFullMessage(Stream), SENDER)
		end
		Handler(Stream)
		if Fits(Stream, Lead, Rest, Aligned, Bytes) then
			return
		end
	end
	error(CannotFitMessage(Stream, `a message of {Lead + Rest} bits and {Bytes} bytes`), SENDER)
end
