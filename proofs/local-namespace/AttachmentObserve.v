(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith.
Require AttachmentBarrier HandleSession.
(* Open, stat, seek and read all inspect a pin before using it. The operation
   may still refuse after selection. No premise that the attachment slot map
   is already well indexed is used here. *)
Section Observe.
Context {Tag Store Result:Type}.
Variables (id:list N) (n:N) (slots:N->option (@AttachmentBarrier.handle Tag))
 (tag:Tag) (eqt:forall x y:Tag,{x=y}+{x<>y}) (store:Store)
 (get:Store->nat->option AttachmentBarrier.pin)
 (query:list N->N->AttachmentBarrier.pin->option Result).
Definition observed active := match AttachmentBarrier.admitted id n slots tag eqt store get active with
 |Some (h,v)=>query (AttachmentBarrier.dataset h) (AttachmentBarrier.inode h) v |None=>None end.
Theorem answers_requested_file epoch weak active r : HandleSession.sessions epoch tag weak ->
 (forall h, slots n=Some h -> In (AttachmentBarrier.token h) weak) -> observed active=Some r ->
 exists h v, active=true /\ slots n=Some h /\ AttachmentBarrier.dataset h=id /\ AttachmentBarrier.inode h=n /\
 HandleSession.birth (AttachmentBarrier.token h)=epoch /\ get store (HandleSession.serial (AttachmentBarrier.token h))=Some v /\ query id n v=Some r.
Proof. intros Hist InSlots;unfold observed;destruct (AttachmentBarrier.admitted _ _ _ _ _ _ _ _) as [[h v]|] eqn:A;try discriminate.
 apply AttachmentBarrier.selected in A as (W&S&D&I&T&V); apply (HandleSession.token_identity _ _ _ Hist _ (InSlots h S)) in T.
 rewrite D,I;intro R;exists h,v;repeat split;auto. Qed.
Theorem no_crossed_observation h : slots n=Some h -> (AttachmentBarrier.dataset h<>id \/ AttachmentBarrier.inode h<>n) ->
 observed true=None /\ observed (AttachmentBarrier.writer_after (AttachmentBarrier.admit id n slots true))=None.
Proof. intros S Bad. pose proof (AttachmentBarrier.wrong_index id n slots h S Bad) as A. unfold observed,AttachmentBarrier.admitted;rewrite A;split;reflexivity. Qed.
End Observe.
