local function PackAscii(Stream: buffer, At: number, Text: string, Length: number): boolean
	-- Each eight characters' seven bits, the first lowest, in seven bytes. False if a byte of
	-- the text is not ASCII, for the caller to refuse; what was written then goes unused.
	local Seen = 0
	local Index = 1
	while Index + 7 <= Length do
		local A, B, C, D, E, F, G, H = string.byte(Text, Index, Index + 7)
		Seen = bit32.bor(Seen, A, B, C, D, E, F, G, H)
		buffer.writeu32(Stream, At, A + B * 128 + C * 16384 + D * 2097152 + bit32.lshift(bit32.band(E, 15), 28))
		local High = bit32.rshift(E, 4) + F * 8 + G * 1024 + H * 131072
		buffer.writeu16(Stream, At + 4, bit32.band(High, 0xFFFF))
		buffer.writeu8(Stream, At + 6, bit32.rshift(High, 16))
		Index += 8
		At += 7
	end
	if Index <= Length then
		-- The last characters, fewer than eight, in only the bytes their bits reach.
		local A, B, C, D, E, F, G = string.byte(Text, Index, Length)
		B, C, D, E, F, G = B or 0, C or 0, D or 0, E or 0, F or 0, G or 0
		Seen = bit32.bor(Seen, A, B, C, D, E, F, G)
		local Low = A + B * 128 + C * 16384 + D * 2097152 + bit32.lshift(bit32.band(E, 15), 28)
		local High = bit32.rshift(E, 4) + F * 8 + G * 1024
		for Byte = 0, (7 * (Length - Index + 1) + 7) // 8 - 1 do
			local Value = if Byte < 4 then bit32.extract(Low, Byte * 8, 8) else bit32.extract(High, Byte * 8 - 32, 8)
			buffer.writeu8(Stream, At + Byte, Value)
		end
	end
	return Seen < 128
end
