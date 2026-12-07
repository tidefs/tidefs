(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotRetire SlotStable ReceiptTree ReceiptLifetime BeatWrite EventCycle BeatHistory PlanPath HashLoadTree HashPair LeafStart MessageSchedule RoundWrite RoundCycle RoundHistory MixRound MixCycle FoldValue FoldCycle FoldIndex ChunkTree ChunkRuns ChunkHistory ParentTree ParentRuns ParentCycle.
Local Notation regs := (ContextEnv.(env_t) R).
Definition seven (seed msg:bits 512) := fold_cv (rounds_from seed msg 7).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Lemma subtree_kept s b : @walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash FrameHash.LeftTree) [1726] subtree_plan (sample_ctx b) middle_path None = ([],middle_checks s b,None).
Proof. reflexivity. Qed.
Local Opaque mix_round schedule_at fold_cv subtree_plan parent_transition root_seed parent_seed.
(* Six committed steps bring either kind of parent to the input of round 6.
   No assumption about child provenance is needed to evaluate those words. *)
Lemma at_seventh (s:regs) h : phase s = Bits.of_nat 3 3 -> round_index s = 0%N -> clean_span s h -> firings s h = 6 ->
 let last := run_ticks s h in quiet_span s h /\ phase last = Bits.of_nat 3 3 /\ round_index last = 6%N /\ node_id last = node_id s /\
 seventh (mixing last) (message last) = seven (mixing s) (message s).
Proof. intros P R Span Six last. destruct (compiled_schedule_prefix s h P R Span ltac:(lia)) as (Q & Ph & Msg & I).
 pose proof (compiled_mix_prefix s h P R Span ltac:(lia)) as Mix. destruct (keep_span s h P R Span ltac:(lia)) as [N _].
 rewrite Six in I,Mix,Msg. split;[exact Q|]. split;[exact (eq_trans Ph P)|]. split;[exact I|]. exact (conj N (f_equal2 seventh Mix Msg)). Qed.
Theorem parent_block (s:regs) h finish : phase s = Bits.of_nat 3 3 -> round_index s = 0%N -> node_id s = Bits.of_nat 2 1 -> mixing s = parent_seed ->
 clean_span s h -> firings s h = 6 -> let last := run_ticks s h in fired last finish = true -> uninterrupted last finish ->
 quiet_span s (finish::h) /\ parent_transition (chunk_index s) (left_tree s) (seven parent_seed (message s)) (compiled_state last finish).
Proof. intros P R Node Init Span Six last F Clean. destruct (at_seventh _ _ P R Span Six) as (Q & Ph & I & N & V).
 destruct (compiled_parent_finish last finish F Ph I (eq_trans N Node) Clean) as [E Result]. split;[exact (conj Q E)|].
 pose proof (f_equal (@Bits.to_N 2) (kept_until_last _ _ chunk_tree round_chunk s h P R Span ltac:(lia))) as Idx.
 change (chunk_index last = chunk_index s) in Idx. pose proof (kept_until_last _ _ subtree_tree subtree_kept s h P R Span ltac:(lia)) as L.
 change (left_tree last = left_tree s) in L. fold last in V. rewrite Idx,L,V,Init in Result. exact Result. Qed.
Theorem root_block (s:regs) h finish : phase s = Bits.of_nat 3 3 -> round_index s = 0%N -> node_id s = Bits.of_nat 2 2 -> mixing s = root_seed ->
 clean_span s h -> firings s h = 6 -> let last := run_ticks s h in fired last finish = true -> uninterrupted last finish -> let next := compiled_state last finish in
 quiet_span s (finish::h) /\ chain next = seven root_seed (message s) /\ phase next = Bits.of_nat 3 4.
Proof. intros P R Node Init Span Six last F Clean next. destruct (at_seventh _ _ P R Span Six) as (Q & Ph & I & N & V).
 destruct (compiled_root_finish last finish F Ph I (eq_trans N Node) Clean) as (E & CV & Hold).
 split;[exact (conj Q E)|]. rewrite Init in V. exact (conj (eq_trans CV V) Hold). Qed.
Local Transparent parent_transition.
(* At the last non-root parent, continue through the root using the actual
   committed state as the start of the next seven rounds. *)
Theorem final_parent_to_digest (s:regs) h finish k retire : phase s = Bits.of_nat 3 3 -> round_index s = 0%N -> node_id s = Bits.of_nat 2 1 -> mixing s = parent_seed -> chunk_index s = 3%N ->
 clean_span s h -> firings s h = 6 -> let last := run_ticks s h in fired last finish = true -> uninterrupted last finish ->
 let root := compiled_state last finish in clean_span root k -> firings root k = 6 -> let final := run_ticks root k in fired final retire = true -> uninterrupted final retire ->
 let next := compiled_state final retire in quiet_span s (finish::h) /\ quiet_span root (retire::k) /\ phase next = Bits.of_nat 3 4 /\
 chain next = seven root_seed (vect_app (left_tree s) (seven parent_seed (message s))).
Proof. intros P R N Init Idx A Six last F C root B Six' final F' C' next.
 destruct (parent_block _ _ _ P R N Init A Six F C) as [Q Start]. unfold parent_transition in Start. rewrite Idx in Start.
 destruct Start as (Msg & Seed & Node & Zero & Phase). destruct (root_block root k retire Phase Zero Node Seed B Six' F' C') as (Q' & CV & Hold).
 exact (conj Q (conj Q' (conj Hold (eq_trans CV (f_equal (seven root_seed) Msg))))). Qed.
