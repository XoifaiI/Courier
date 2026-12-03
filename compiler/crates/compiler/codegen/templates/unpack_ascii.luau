local function UnpackAscii(Source: buffer, At: number, Length: number): string
	-- Every seven bits read back as a character below 128, so any bytes make ASCII.
	local Scratch = ASCII_SCRATCH
	if buffer.len(Scratch) < Length + 8 then
		Scratch = buffer.create(math.max(Length + 8, buffer.len(Scratch) * 2))
		ASCII_SCRATCH = Scratch
	end
	local Out = 0
	local Groups = Length // 8
	local Low, High = 0, 0
	for Group = 1, Groups + 1 do
		if Group <= Groups then
			Low = buffer.readu32(Source, At)
			High = buffer.readu16(Source, At + 4) + buffer.readu8(Source, At + 6) * 65536
		elseif Out < Length then
			-- The last characters, in only the bytes their bits reach.
			Low, High = 0, 0
			for Byte = 0, (7 * (Length - Out) + 7) // 8 - 1 do
				local Value = buffer.readu8(Source, At + Byte)
				if Byte < 4 then
					Low += Value * 256 ^ Byte
				else
					High += Value * 256 ^ (Byte - 4)
				end
			end
		else
			break
		end
		buffer.writeu32(
			Scratch,
			Out,
			bit32.band(Low, 127)
				+ bit32.extract(Low, 7, 7) * 256
				+ bit32.extract(Low, 14, 7) * 65536
				+ bit32.extract(Low, 21, 7) * 16777216
		)
		buffer.writeu32(
			Scratch,
			Out + 4,
			bit32.rshift(Low, 28)
				+ bit32.band(High, 7) * 16
				+ bit32.extract(High, 3, 7) * 256
				+ bit32.extract(High, 10, 7) * 65536
				+ bit32.extract(High, 17, 7) * 16777216
		)
		At += 7
		Out += 8
	end
	return buffer.readstring(Scratch, 0, Length)
end
