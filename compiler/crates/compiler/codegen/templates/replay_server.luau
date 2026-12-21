local function ReplayServer(Sender: any): ()
	local Fns = STAGED_FNS
	local Arities = STAGED_ARITIES
	local Args = STAGED_ARGS
	local Count = STAGED_COUNT
	local ArgCount = STAGED_ARG_COUNT
	STAGED_COUNT = 0
	STAGED_ARG_COUNT = 0
	STAGED_BUSY = true
	local At = 0
	for Index = 1, Count do
		local Arity = Arities[Index]
		local Fn = Fns[Index]
		if Arity == 1 then
			At += 1
			Fn(Sender, Args[At])
		elseif Arity == 0 then
			Fn(Sender)
		elseif Arity == 2 then
			Fn(Sender, Args[At + 1], Args[At + 2])
			At += 2
		elseif Arity == 3 then
			Fn(Sender, Args[At + 1], Args[At + 2], Args[At + 3])
			At += 3
		else
			Fn(Sender, table.unpack(Args, At + 1, At + Arity))
			At += Arity
		end
	end
	if Count <= KEPT_STAGED_CALLS and ArgCount <= KEPT_STAGED_ARGS then
		-- Arities holds only numbers (no GC references), so only Fns and Args need clearing.
		table.clear(Fns)
		table.clear(Args)
		STAGED_FNS = Fns
		STAGED_ARITIES = Arities
		STAGED_ARGS = Args
	else
		STAGED_FNS = {}
		STAGED_ARITIES = {}
		STAGED_ARGS = {}
	end
	STAGED_BUSY = false
end
