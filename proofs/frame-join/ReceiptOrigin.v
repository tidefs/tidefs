(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable SlotVerdict ReceiptWrite ReceiptCycle.
Require ReceiptRefinement FrameJoin.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Definition edge (s:ContextEnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) :=
 Bits.single (lower_r s).[ReceiptSeen] = false /\ Bits.single (compiled_state s io).[ReceiptSeen] = true.
Definition incoming (s:ContextEnv.(env_t) R) io := reply (lower_r s) (lower_sigma io).
Lemma rise_sample (s:state) word b : Bits.single s.[ReceiptSeen] = false ->
 receipt_value s (sample_word word b) = true ->
 valid 259 b = false /\ valid 387 word = false /\ receipt_listens s b = true /\ receipt_matches s b = true.
Proof. unfold sample_word. destruct (valid 259 b || valid 387 word) eqn:C.
 - intros _ H. change (false=true) in H. discriminate.
 - apply Bool.orb_false_iff in C as [R V]. unfold receipt_value. intros H. rewrite R,H.
   destruct (open_slot s && valid 258 b); [discriminate|].
   cbn [orb]. rewrite Bool.andb_true_iff. tauto.
Qed.
Theorem compiled_receipt_origin s io : edge s io -> let r := lower_r s in let b := incoming s io in
 valid 259 b = false /\ valid 387 (offer r) = false /\ receipt_listens r b = true /\
 valid 1212 b = true /\ valid 816 r.[Command] = true /\ Bits.slice 1213 512 b = command_record r.
Proof.
 intros [Old New]. rewrite compiled_receipt in New. unfold latch_after in New.
 destruct (fire (lower_r s) (lower_sigma io)); [|pose proof (eq_trans (eq_sym Old) New) as Bad; discriminate].
 change (receipt_value (lower_r s) (sample_word (offer (lower_r s)) (incoming s io)) = true) in New.
 destruct (rise_sample _ _ _ Old New) as (R & V & L & M). unfold receipt_matches in M.
 rewrite !Bool.andb_true_iff,eq_word_iff in M. destruct M as [[Rx J] W]. exact (conj R (conj V (conj L (conj Rx (conj J W))))).
Qed.
Definition captured (s:state) := let halves := @vect_split bool 64 64 (command_tag s) in
 ReceiptRefinement.Fields (fst halves) (snd halves) (Bits.slice 817 64 s.[Command])
   (Bits.slice 881 64 s.[Command]) (expected s).
Lemma captured_record (s:state) : ReceiptRefinement.pack (captured s) = command_record s.
Proof. unfold captured,ReceiptRefinement.pack,ReceiptRefinement.tag,command_record.
 cbn [ReceiptRefinement.sid ReceiptRefinement.op ReceiptRefinement.ticket ReceiptRefinement.handle ReceiptRefinement.digest].
 exact (f_equal (fun t:bits 128 => vect_app (vect_app (vect_app t (Bits.slice 817 64 s.[Command]))
   (Bits.slice 881 64 s.[Command])) (expected s)) (eq_sym (@vect_app_split bool 64 64 (command_tag s)))). Qed.
(* Incoming records must have an admitted, fenced publisher. The premise does
   not name the consumer as that publisher; equal wire identity plus freshness
   establish that the fence was for this very admission. *)
Section Delivery.
Context {frame reference:Type} (ok:reference -> frame -> Prop) (digest_of:reference -> bits 256).
Theorem receipt_edge_refines (s:ContextEnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) h c v : FrameJoin.run ok h (FrameJoin.Pending c v false) ->
 ReceiptRefinement.recorded h c -> ReceiptRefinement.represents digest_of (captured (lower_r s)) c ->
 (valid 1212 (incoming s io) = true -> ReceiptRefinement.published digest_of h (Bits.slice 1213 512 (incoming s io))) ->
 edge s io -> FrameJoin.step ok h (FrameJoin.Pending c v false) (FrameJoin.Receipt c) (FrameJoin.waiting c v true).
Proof. intros Run C [Name _] Pub Rise. destruct (compiled_receipt_origin _ _ Rise) as (_ & _ & _ & Rx & _ & M).
 destruct (Pub Rx) as (fields & producer & Wire & [Other _] & P & F).
 pose proof (ReceiptRefinement.pack_injective fields (captured (lower_r s))
   (eq_trans (eq_sym Wire) (eq_trans M (eq_sym (captured_record (lower_r s)))))) as E. subst fields.
 assert (producer = c) by (apply (ReceiptRefinement.admissions_unique ok h _ Run); [exact P|exact C|exact (eq_trans Other (eq_sym Name))]).
 subst producer. now apply FrameJoin.SReceipt.
Qed.
End Delivery.

Require FileProducer FileDelivery.
Section FileEdge.
Context {frame reference:Type} (ok:reference -> frame -> Prop) (digest_of:reference -> bits 256).
Context (frame_eq:forall x y:frame, {x=y}+{x<>y}) (env:@FileProducer.replies frame reference).
Lemma producer_preserves_recorded (producer c:@FrameJoin.command frame reference) covered log before :
 ReceiptRefinement.recorded before c -> ReceiptRefinement.recorded (FileProducer.project producer covered log before) c.
Proof. unfold ReceiptRefinement.recorded,FileProducer.project. intro C. induction log as [|o t IH]; [exact C|].
 cbn [fold_right]. destruct o; auto; try (now right). destruct ok0,covered; auto; now right.
Qed.
(* The file command may differ from the pending consumer. Its successful
   return and intact wire delivery discharge publication, not identity. *)
Theorem file_receipt_edge (s:ContextEnv.(env_t) R) (io:forall p, Sig_denote (Sigma p))
 before producer c v q n returned covered fields :
 FrameJoin.run ok before (FrameJoin.Pending c v false) -> ReceiptRefinement.recorded before producer ->
 ReceiptRefinement.recorded before c -> ReceiptRefinement.represents digest_of (captured (lower_r s)) c ->
 ReceiptRefinement.represents digest_of fields returned -> (FileProducer.sync_ok env = true -> covered=true) ->
 FileProducer.result (FileProducer.run producer frame_eq env q n) = FileProducer.Confirmed returned ->
 vect_to_list (Bits.slice 1213 512 (incoming s io)) = flat_map FileDelivery.lanes (FileDelivery.wire_bytes fields) ->
 edge s io -> let h := FileProducer.project producer covered (FileProducer.log (FileProducer.run producer frame_eq env q n)) before in
 FrameJoin.run ok (FrameJoin.Receipt c :: h) (FrameJoin.waiting c v true).
Proof. intros Run Admitted Current Rep Fields Cover Confirmed Wire Rise h.
 destruct (FileDelivery.produced_word_is_published ok digest_of producer frame_eq env q n returned before _ covered fields _
  Run Admitted Fields Cover Confirmed Wire) as [After Pub].
 eapply FrameJoin.Next; [exact After|]. eapply (receipt_edge_refines ok digest_of s io h c v); try eassumption.
 - apply producer_preserves_recorded. exact Current.
 - intros _. exact Pub.
Qed.
End FileEdge.
