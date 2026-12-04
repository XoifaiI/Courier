local function UnpackAscii(Source: buffer, At: number, Length: number): string
	local Scratch = ASCII_SCRATCH
	if buffer.len(Scratch) < Length + 8 then
		Scratch = buffer.create(math.max(Length + 8, buffer.len(Scratch) * 2))
		ASCII_SCRATCH = Scratch
	end
	local Out = 0
	for _ = 1, bit32.rshift(Length + 7, 3) do
		local Low = buffer.readu32(Source, At)
		local High = buffer.readu32(Source, At + 3)
		buffer.writeu32(
			Scratch,
			Out,
			bit32.bor(
				bit32.band(Low, 0x7F),
				bit32.lshift(bit32.band(Low, 0x3F80), 1),
				bit32.lshift(bit32.band(Low, 0x1FC000), 2),
				bit32.lshift(bit32.band(Low, 0xFE00000), 3)
			)
		)
		buffer.writeu32(
			Scratch,
			Out + 4,
			bit32.bor(
				bit32.band(bit32.rshift(High, 4), 0x7F),
				bit32.band(bit32.rshift(High, 3), 0x7F00),
				bit32.band(bit32.rshift(High, 2), 0x7F0000),
				bit32.band(bit32.rshift(High, 1), 0x7F000000)
			)
		)
		At += 7
		Out += 8
	end
	return buffer.readstring(Scratch, 0, Length)
end
