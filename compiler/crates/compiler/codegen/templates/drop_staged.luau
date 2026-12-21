local function DropStaged(): ()
	if STAGED_COUNT == 0 then
		return
	end
	if STAGED_COUNT <= KEPT_STAGED_CALLS and STAGED_ARG_COUNT <= KEPT_STAGED_ARGS then
		-- STAGED_ARITIES holds only numbers (no GC references), so only Fns and Args need clearing.
		table.clear(STAGED_FNS)
		table.clear(STAGED_ARGS)
	else
		STAGED_FNS = {}
		STAGED_ARITIES = {}
		STAGED_ARGS = {}
	end
	STAGED_COUNT = 0
	STAGED_ARG_COUNT = 0
end
