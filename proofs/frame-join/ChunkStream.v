(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify SlotRetire ReceiptLifetime BeatWrite EventCycle BeatHistory HashPair LeafSeed LeafStart MessageSchedule RoundCycle RoundHistory MixCycle FoldValue FoldCycle FoldHistory ChunkRuns ChunkCycle ParentCycle ParentHistory InputPause BlockStep.
Local Notation regs := (ContextEnv.(env_t) R).
(* Packets and their words below are chronological. The actual circuit's
   run_ticks and frame_words use newest-first lists. *)
Record packet := Packet { timing : segment; low_word : bits 256; high_word : bits 256 }.
Definition message_of p := vect_app (low_word p) (high_word p).
Definition valid_packet (s:regs) p := complete_block s (timing p) (low_word p) (high_word p).
Fixpoint accepted (s:regs) ps := match ps with [] => True | p::rest => valid_packet s p /\ accepted (after s (timing p)) rest end.
Fixpoint stream_ticks ps : list responder := match ps with [] => [] | p::rest => stream_ticks rest ++ ticks (timing p) end.
Fixpoint wire_words ps := match ps with [] => [] | p::rest => low_word p :: high_word p :: wire_words rest end.
(* Pure BLAKE3 chunk fold: no simulator state, ticks or port callbacks. *)
Fixpoint chain_blocks (c i:N) (cv:bits 256) (blocks:list (bits 512)) := match blocks with [] => cv | m::rest => chain_blocks c (N.succ i) (compress_leaf c i cv m) rest end.
Definition chunk_cv c blocks := chain_blocks c 0 blake_iv blocks.
Local Opaque fold_cv rounds_from chunk_transition.
Lemma compressor_starts_with_iv c cv m : compress_leaf c 0 cv m = compress_leaf c 0 blake_iv m.
Proof. unfold compress_leaf. apply (f_equal (fun z => fold_cv (rounds_from z m 7))). reflexivity. Qed.
Local Opaque compress_leaf.
Lemma initial_chain c cv b rest : chain_blocks c 0 cv (b::rest) = chunk_cv c (b::rest).
Proof. cbn [chunk_cv chain_blocks]. now rewrite (compressor_starts_with_iv c cv b). Qed.
Lemma prefix_chain ps : forall (s:regs), phase s = Bits.of_nat 3 1 -> accepted s ps -> (block_index s + N.of_nat (List.length ps) <= 15)%N ->
 let next := run_ticks s (stream_ticks ps) in phase next = Bits.of_nat 3 1 /\ block_index next = (block_index s + N.of_nat (List.length ps))%N /\
 chunk_index next = chunk_index s /\ left_child next = left_child s /\ chain next = chain_blocks (chunk_index s) (block_index s) (chain s) (List.map message_of ps).
Proof. induction ps as [|p ps IH]; intros s Ph A B; cbv zeta.
 - cbn [stream_ticks run_ticks List.map chain_blocks List.length]. rewrite N.add_0_r. auto 8.
 - destruct A as [V Rest]. cbn [List.length] in B. destruct (ordinary_segment s (timing p) _ _ V Ph ltac:(lia)) as (CV & Idx & P & C & L).
   set (a := after s (timing p)) in *. assert (Bound:(block_index a + N.of_nat (List.length ps) <= 15)%N) by (rewrite Idx; lia).
   destruct (IH a P Rest Bound) as (P' & I' & C' & L' & CV'). cbn [stream_ticks]. rewrite run_append. fold (after s (timing p)). fold a.
   split; [exact P'|]. split;[rewrite I',Idx; cbn [List.length]; lia|]. split;[exact (eq_trans C' C)|]. split;[exact (eq_trans L' L)|].
   rewrite CV',C,Idx,CV. reflexivity. Qed.
Lemma quiet_append (s:regs) h early : quiet_span (run_ticks s early) h -> frame_words s (h ++ early) = frame_words s early.
Proof. induction h as [|io t IH]; [reflexivity|]. intros [Q E]. cbn [app frame_words]. rewrite run_append,E. exact (IH Q). Qed.
Lemma packet_words (s:regs) early p : let ready := run_ticks s early in phase ready = Bits.of_nat 3 1 -> valid_packet ready p ->
 frame_words s (ticks (timing p) ++ early) = high_word p :: low_word p :: frame_words s early.
Proof. intros ready Ph (Before & L & Between & H & A & Six & F & Clean). set (t:=timing p) in *.
 destruct (input_pause_span false _ _ Ph Before) as [Lo Qlo].
 destruct (compiled_low _ _ _ L (eq_trans (same_phase _ _ Lo) Ph)) as [_ Two].
 destruct (input_pause_span true _ _ Two Between) as [Hi Qhi].
 destruct (compiled_leaf_start _ _ _ H (eq_trans (same_phase _ _ Hi) Two)) as (P & _ & _ & R & _).
 pose proof (f_equal (@Bits.to_N 3) R) as Zero. destruct (at_seventh _ _ P Zero A Six) as (Q & LastPh & I & _).
 destruct (finish_tick _ _ F LastPh I Clean) as [_ E].
 set (l:=low_ticks t ++ early). set (h:=before_high t ++ l).
 assert (Low:run_ticks s l=half_state ready t) by (unfold l,low_ticks;cbn [app run_ticks];rewrite run_append;reflexivity).
 assert (High:run_ticks s h=high_ready ready t) by (unfold h;rewrite run_append,Low;reflexivity).
 assert (WL:frame_words s l=low_word p::frame_words s early).
 { unfold l,low_ticks;cbn [app frame_words]. rewrite run_append. fold ready. fold (low_ready ready t).
   rewrite L,(quiet_append s _ early Qlo). reflexivity. }
 assert (WH:frame_words s h=frame_words s l) by (apply quiet_append; now rewrite Low).
 assert (T:input_ticks t ++ early = high_io t::h) by (unfold input_ticks,h,l;cbn [app];now rewrite <- app_assoc).
 unfold ticks. rewrite <- app_assoc,T.
 rewrite quiet_append.
 - cbn [frame_words]. rewrite High,H,WH,WL. reflexivity.
 - cbn [run_ticks quiet_span]. rewrite High. exact (conj Q E).
Qed.
Lemma stream_words ps : forall (s:regs) early, let ready := run_ticks s early in phase ready = Bits.of_nat 3 1 -> accepted ready ps ->
 (block_index ready + N.of_nat (List.length ps) <= 16)%N -> frame_words s (stream_ticks ps ++ early) = rev (wire_words ps) ++ frame_words s early.
Proof. induction ps as [|p ps IH]; intros s early ready Ph A B; [reflexivity|]. destruct A as [V Rest]. cbn [List.length] in B.
 pose proof (packet_words s early p Ph V) as W. cbn [stream_ticks]. rewrite <- app_assoc.
 destruct ps as [|p' ps]; [exact W|]. assert (Body:(block_index ready < 15)%N) by (cbn [List.length] in B; lia).
 destruct (ordinary_segment _ _ _ _ V Ph Body) as (_ & Idx & P & _). set (later := ticks (timing p) ++ early).
 assert (Next:run_ticks s later = after ready (timing p)) by (unfold later,after; now rewrite run_append).
 assert (Continuation:frame_words s (stream_ticks (p'::ps) ++ later) = rev (wire_words (p'::ps)) ++ frame_words s later).
 { apply IH; cbv zeta; rewrite Next; [exact P|exact Rest|rewrite Idx; lia]. }
 fold later. rewrite Continuation. unfold later at 1. rewrite W. cbn [wire_words rev]. rewrite <- !app_assoc. reflexivity. Qed.
Theorem accepted_chunk (s:regs) prefix final : List.length prefix = 15 -> phase s = Bits.of_nat 3 1 -> block_index s = 0%N -> accepted s prefix ->
 let last := run_ticks s (stream_ticks prefix) in valid_packet last final -> let next := after last (timing final) in
 block_index next = 0%N /\ chunk_transition (chunk_index s) (left_child s) (chunk_cv (chunk_index s) (List.map message_of prefix ++ [message_of final])) next.
Proof. intros Len Ph Zero A last End next. destruct (prefix_chain prefix s Ph A ltac:(rewrite Len,Zero; reflexivity)) as (P & I & C & L & V).
 fold last in P,I,C,L,V. rewrite Len,Zero in I. destruct (last_segment _ _ _ _ End P I) as [B T]. split;[exact B|]. rewrite C,L,V,Zero in T.
 assert (Append:forall c i cv ps, chain_blocks c i cv (ps ++ [message_of final]) = compress_leaf c (i + N.of_nat (List.length ps)) (chain_blocks c i cv ps) (message_of final)).
 { intros c i cv ps. revert i cv. induction ps as [|m t IH]; intros i cv; cbn [app chain_blocks List.length]; [now rewrite N.add_0_r|].
   rewrite IH. f_equal. lia. }
 assert (Nonempty:List.map message_of prefix ++ [message_of final] <> []) by (destruct (List.map message_of prefix); discriminate).
 unfold chunk_cv.
 replace (chain_blocks (chunk_index s) 0 blake_iv (List.map message_of prefix ++ [message_of final])) with
   (chain_blocks (chunk_index s) 0 (chain s) (List.map message_of prefix ++ [message_of final])).
 - rewrite Append,length_map,Len. exact T.
 - destruct (List.map message_of prefix ++ [message_of final]) as [|b rest];[contradiction|apply initial_chain]. Qed.

Lemma accepted_snoc ps : forall s p, accepted s (ps ++ [p]) <-> accepted s ps /\ valid_packet (run_ticks s (stream_ticks ps)) p.
Proof. induction ps as [|a ps IH]; intros s p; cbn [app accepted stream_ticks run_ticks]; [tauto|]. rewrite run_append. fold (after s (timing a)). rewrite IH. tauto. Qed.
Lemma ticks_snoc ps p : stream_ticks (ps ++ [p]) = ticks (timing p) ++ stream_ticks ps.
Proof. induction ps as [|a ps IH]; cbn [app stream_ticks]; [now rewrite !app_nil_r|]. now rewrite IH,app_assoc. Qed.
(* Covers both saved-leaf provenance and the input to the non-root parent:
   the second chunk runs on the first chunk's actual compiled output. *)
Definition chunk_result c ps := chunk_cv c (List.map message_of ps).
Lemma whole_chunk ps (s:regs) : List.length ps = 16 -> phase s = Bits.of_nat 3 1 -> block_index s = 0%N -> accepted s ps ->
 let next := run_ticks s (stream_ticks ps) in block_index next = 0%N /\ chunk_transition (chunk_index s) (left_child s) (chunk_result (chunk_index s) ps) next.
Proof. revert s. induction ps as [|p ps _] using rev_ind; intros s Len P I A;[discriminate|].
 rewrite length_app in Len. cbn in Len. apply accepted_snoc in A as [V W]. pose proof (accepted_chunk s ps p ltac:(lia) P I V W) as T.
 rewrite ticks_snoc,run_append. unfold chunk_result. rewrite map_app. exact T. Qed.
Local Transparent chunk_transition.

Theorem accepted_pair first second (s:regs) : List.length first = 16 -> List.length second = 16 -> phase s = Bits.of_nat 3 1 -> block_index s = 0%N ->
 N.odd (chunk_index s) = false -> accepted s first -> let half := run_ticks s (stream_ticks first) in accepted half second ->
 let next := run_ticks half (stream_ticks second) in let c := chunk_index s in
 frame_words s (stream_ticks second ++ stream_ticks first) = rev (wire_words second) ++ rev (wire_words first) /\
 message next = vect_app (chunk_result c first) (chunk_result (N.succ c) second) /\ mixing next = ChunkRuns.parent_seed /\
 node_id next = Bits.of_nat 2 1 /\ round_index next = 0%N /\ phase next = Bits.of_nat 3 3 /\ chunk_index next = N.succ c.
Proof. intros Len Len' P I Even A half A' next c. destruct (whole_chunk first s Len P I A) as [B T].
 unfold chunk_transition in T. rewrite Even in T. fold half in B,T. destruct T as (Left & Idx & P').
 destruct (whole_chunk second half Len' P' B A') as [_ U]. unfold chunk_transition in U. rewrite Idx,N.odd_succ,<- N.negb_odd,Even in U.
 rewrite Left in U. split;[|exact U]. pose proof (stream_words first s [] P A ltac:(cbn [run_ticks]; rewrite I,Len; reflexivity)) as W.
 rewrite !app_nil_r in W. pose proof (stream_words second s (stream_ticks first) P' A' ltac:(fold half; rewrite B,Len';reflexivity)) as W'.
 now rewrite W in W'. Qed.
