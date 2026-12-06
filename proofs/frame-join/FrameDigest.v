(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify SlotRetire ReceiptLifetime BeatWrite EventCycle BeatHistory HashPair LeafSeed LeafStart MessageSchedule RoundCycle RoundHistory MixCycle FoldCycle ChunkRuns ChunkCycle ParentRuns ParentCycle ParentHistory BlockStep ChunkStream TreePreserve CommandStream.
Local Notation regs := (ContextEnv.(env_t) R).
Definition part s ps := run_ticks s (stream_ticks ps).
Definition pair_ticks a b := stream_ticks b ++ stream_ticks a.
Definition pair_end s a b := part (part s a) b.
Definition supplied s a b := List.length a=16 /\ List.length b=16 /\ accepted s a /\ accepted (part s a) b.
Definition children i a b := vect_app (chunk_result i a) (chunk_result (N.succ i) b).
Record rounds := Rounds { six_ticks:list responder; last_tick:responder }.
Definition round_ticks t := last_tick t :: six_ticks t.
Definition compressed s t := run_ticks s (round_ticks t).
Definition completes s t := let last := run_ticks s (six_ticks t) in clean_span s (six_ticks t) /\ firings s (six_ticks t)=6 /\ fired last (last_tick t)=true /\ uninterrupted last (last_tick t).
Local Opaque chunk_result seven parent_seed root_seed vect_app.
Lemma pair_state s i a b : supplied s a b -> phase s = Bits.of_nat 3 1 -> block_index s=0%N -> chunk_index s=i -> N.odd i=false ->
 let next := pair_end s a b in block_index next=0%N /\ left_tree next=left_tree s /\ message next=children i a b /\ mixing next=parent_seed /\
 node_id next=Bits.of_nat 2 1 /\ round_index next=0%N /\ phase next=Bits.of_nat 3 3 /\ chunk_index next=N.succ i /\ no_start s (pair_ticks a b).
Proof. intros (La & Lb & A & B) P I <- Even next.
 destruct (accepted_pair _ _ _ La Lb P I Even A B) as (_ & Msg & Init & Node & R & Ph & Idx).
 destruct (whole_chunk a s La P I A) as [Zero T]. unfold chunk_transition in T. rewrite Even in T. destruct T as (_ & _ & P').
 destruct (whole_chunk b (part s a) Lb P' Zero B) as [Zero' _]. split;[exact Zero'|]. split.
 - exact (eq_trans (chunk_tree_held b (part s a) P' B ltac:(unfold part;rewrite Zero,Lb;reflexivity)) (chunk_tree_held a s P A ltac:(rewrite I,La;reflexivity))).
 - split;[exact Msg|]. split;[exact Init|]. split;[exact Node|]. split;[exact R|]. split;[exact Ph|]. split;[exact Idx|].
   apply no_start_app;[apply (stream_no_start a s P A);now rewrite I,La|].
   apply (stream_no_start b (part s a) P' B). unfold part. now rewrite Zero,Lb.
Qed.
Lemma pair_words s early a b : let start := run_ticks s early in supplied start a b -> phase start=Bits.of_nat 3 1 -> block_index start=0%N -> N.odd (chunk_index start)=false ->
 frame_words s (pair_ticks a b ++ early) = rev (wire_words b) ++ rev (wire_words a) ++ frame_words s early.
Proof. intros start (La & Lb & A & B) P I Even. destruct (whole_chunk a start La P I A) as [Zero T]. unfold chunk_transition in T. rewrite Even in T. destruct T as (_ & _ & P').
 pose proof (stream_words a s early P A ltac:(fold start; rewrite I,La;reflexivity)) as W.
 set (later:=stream_ticks a ++ early). assert (Next:run_ticks s later=part start a) by (unfold later,part; apply run_append).
 assert (W':frame_words s (stream_ticks b ++ later) = rev (wire_words b) ++ frame_words s later).
 { apply stream_words; cbv zeta; rewrite Next;[exact P'|exact B|unfold part;rewrite Zero,Lb;reflexivity]. }
 unfold pair_ticks. rewrite <- app_assoc. fold later. rewrite W'. unfold later. now rewrite W. Qed.
Definition frame_ticks a b c d left right root := round_ticks root ++ (round_ticks right ++ (pair_ticks c d ++ (round_ticks left ++ pair_ticks a b))).
Definition tree_result a b c d := seven root_seed (vect_app (seven parent_seed (children 0 a b)) (seven parent_seed (children 2 c d))).
(* No internal value is a premise. The slot starts ready for block 0 of
   chunk 0. Only accepted data, commits and clean rounds constrain the trace. *)
Theorem full_frame (s:regs) a b c d left right root : phase s=Bits.of_nat 3 1 -> block_index s=0%N -> chunk_index s=0%N ->
 supplied s a b -> let p := pair_end s a b in completes p left -> let mid := compressed p left in supplied mid c d ->
 let q := pair_end mid c d in completes q right -> let r := compressed q right in completes r root ->
 let hist := frame_ticks a b c d left right root in let held := run_ticks s hist in
 phase held=Bits.of_nat 3 4 /\ chain held=tree_result a b c d /\ frame_words s hist = rev (wire_words a ++ wire_words b ++ wire_words c ++ wire_words d) /\ no_start s hist.
Proof. intros P I J AB p (A & Six & F & U) mid CD q (A' & Six' & F' & U') r (A'' & Six'' & F'' & U'') hist held.
 destruct (pair_state s 0 a b AB P I J eq_refl) as (B0 & _ & M & Seed & Node & R & Ph & Idx & NoAB).
 destruct (parent_block p _ _ Ph R Node Seed A Six F U) as [Quiet T]. unfold parent_transition in T. fold p in Idx. rewrite Idx in T. destruct T as (Save & Two & Ready).
 change (chunk_index mid=2%N) in Two. pose proof (eq_trans (parent_index p _ _ Ph R Node A Six F U) B0) as Bmid.
 destruct (pair_state mid 2 c d CD Ready Bmid Two eq_refl) as (_ & Kept & M' & Seed' & Node' & R' & Ph' & Idx' & NoCD).
 destruct (final_parent_to_digest q _ _ _ _ Ph' R' Node' Seed' Idx' A' Six' F' U' A'' Six'' F'' U'') as (QR & QRoot & Hold & CV).
 assert (AtP:run_ticks s (pair_ticks a b)=p) by (unfold p,pair_end,part,pair_ticks;apply run_append).
 assert (AtMid:run_ticks s (round_ticks left ++ pair_ticks a b)=mid) by (rewrite run_append,AtP;reflexivity).
 set (early := round_ticks left ++ pair_ticks a b) in *. set (more := pair_ticks c d ++ early).
 assert (AtQ:run_ticks s more=q) by (unfold more;rewrite run_append,AtMid;unfold q,pair_end,part,pair_ticks;apply run_append).
 assert (AtR:run_ticks s (round_ticks right ++ more)=r) by (rewrite run_append,AtQ;reflexivity).
 assert (AtHeld:held=compressed r root) by (unfold held,hist,frame_ticks;fold early;fold more;rewrite run_append,AtR;reflexivity).
 split;[exact (eq_trans (f_equal phase AtHeld) Hold)|]. split.
 - refine (eq_trans (f_equal chain AtHeld) (eq_trans CV _)). fold q. fold p in M. change (left_tree mid = seven parent_seed (message p)) in Save. fold q in M',Kept. rewrite Kept,Save,M',M. reflexivity.
 - split.
   + pose proof (pair_words s [] a b AB P I ltac:(cbn [run_ticks];rewrite J;reflexivity)) as W. rewrite !app_nil_r in W.
   assert (Wmid:frame_words s early=frame_words s (pair_ticks a b)) by (apply quiet_append;rewrite AtP;exact Quiet).
   assert (Wq:frame_words s more=rev (wire_words d) ++ rev (wire_words c) ++ frame_words s early).
   { apply pair_words;cbv zeta;rewrite AtMid;[exact CD|exact Ready|exact Bmid|rewrite Two;reflexivity]. }
   assert (Wr:frame_words s (round_ticks right ++ more)=frame_words s more) by (apply quiet_append;rewrite AtQ;exact QR).
   unfold hist,frame_ticks. fold early. fold more. rewrite quiet_append by (rewrite AtR;exact QRoot). rewrite Wr,Wq,Wmid,W. rewrite !rev_app_distr, !app_assoc. reflexivity.
   + assert (First:no_start s early) by (apply no_start_app;[exact NoAB|rewrite AtP;exact (quiet_no_start _ _ Quiet)]).
     assert (Second:no_start s more) by (apply no_start_app;[exact First|now rewrite AtMid]).
     assert (Parents:no_start s (round_ticks right ++ more)) by (apply no_start_app;[exact Second|rewrite AtQ;exact (quiet_no_start _ _ QR)]).
     unfold hist,frame_ticks. fold early. fold more. apply no_start_app;[exact Parents|rewrite AtR;exact (quiet_no_start _ _ QRoot)].
Qed.
