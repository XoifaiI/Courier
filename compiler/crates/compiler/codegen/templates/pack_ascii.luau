local function PackAscii(Stream: buffer, At: number, Text: string, Length: number): boolean
	local Seen = 0
	local Index = 1
	while Index + 7 <= Length do
		local Byte1, Byte2, Byte3, Byte4, Byte5, Byte6, Byte7, Byte8 = string.byte(Text, Index, Index + 7)
		Seen = bit32.bor(Seen, Byte1, Byte2, Byte3, Byte4) -- two calls: past five arguments bit32.bor leaves the fastcall
		Seen = bit32.bor(Seen, Byte5, Byte6, Byte7, Byte8)
		buffer.writeu32(Stream, At, Byte1 + Byte2 * 128 + Byte3 * 16384 + Byte4 * 2097152 + bit32.lshift(Byte5, 28))
		local High = bit32.rshift(Byte5, 4) + Byte6 * 8 + Byte7 * 1024 + Byte8 * 131072
		buffer.writeu16(Stream, At + 4, High)
		buffer.writeu8(Stream, At + 6, bit32.rshift(High, 16))
		Index += 8
		At += 7
	end
	if Index <= Length then
		local Byte1, Byte2, Byte3, Byte4, Byte5, Byte6, Byte7 = string.byte(Text, Index, Length)
		Byte2, Byte3, Byte4, Byte5, Byte6, Byte7 =
			Byte2 or 0, Byte3 or 0, Byte4 or 0, Byte5 or 0, Byte6 or 0, Byte7 or 0
		Seen = bit32.bor(Seen, Byte1, Byte2, Byte3, Byte4)
		Seen = bit32.bor(Seen, Byte5, Byte6, Byte7)
		local Low = Byte1 + Byte2 * 128 + Byte3 * 16384 + Byte4 * 2097152 + bit32.lshift(Byte5, 28)
		local High = bit32.rshift(Byte5, 4) + Byte6 * 8 + Byte7 * 1024
		for Byte = 0, bit32.rshift(7 * (Length - Index + 1) + 7, 3) - 1 do
			local Value = if Byte < 4 then bit32.extract(Low, Byte * 8, 8) else bit32.extract(High, Byte * 8 - 32, 8)
			buffer.writeu8(Stream, At + Byte, Value)
		end
	end
	return Seen < 128
end
