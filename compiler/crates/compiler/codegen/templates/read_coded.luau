local function ReadCoded(Source: buffer, Cursor: number, K: number): (number, number)
	local Window = Peek(Source, Cursor)
	local Zeros = bit32.countrz(Window)
	local N = Zeros + K
	if Zeros + 1 + N <= 25 then
		return bit32.extract(Window, Zeros + 1, N) + bit32.lshift(1, N) - bit32.lshift(1, K), Cursor + Zeros + 1 + N
	end
	Zeros = 0
	while true do
		local Run = bit32.countrz(Peek(Source, Cursor + Zeros))
		if Run < 25 then
			Zeros += Run
			break
		end
		Zeros += 25
		if Zeros > 31 then
			return -1, Cursor
		end
	end
	N = Zeros + K
	if N > 31 then
		return -1, Cursor
	end
	Cursor += Zeros + 1
	local Value = 0
	local Got = 0
	while Got < N do
		local Take = math.min(N - Got, 16)
		Value = bit32.bor(Value, bit32.lshift(bit32.extract(Peek(Source, Cursor), 0, Take), Got))
		Cursor += Take
		Got += Take
	end
	return Value + bit32.lshift(1, N) - bit32.lshift(1, K), Cursor
end
