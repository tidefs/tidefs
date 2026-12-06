(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith.
Require AttachmentPin HandleSession.
(* Open, stat, seek and read all inspect a pin before using it. The operation
   may still refuse after selection. No premise that the attachment slot map
   is already well indexed is used here. *)
Section Observe.
Context {Tag Store Result:Type}.
Variables (id:list N) (n:N) (slots:N->option (@AttachmentPin.handle Tag))
 (tag:Tag) (eqt:forall x y:Tag,{x=y}+{x<>y}) (store:Store)
 (get:Store->nat->option AttachmentPin.pin)
 (query:list N->N->AttachmentPin.pin->option Result).
Definition observed active := match AttachmentPin.admitted id n slots tag eqt store get active with
 |Some (h,v)=>query (AttachmentPin.dataset h) (AttachmentPin.inode h) v |None=>None end.
Theorem answers_requested_file epoch weak active r : HandleSession.sessions epoch tag weak ->
 (forall h, slots n=Some h -> In (AttachmentPin.token h) weak) -> observed active=Some r ->
 exists h v, active=true /\ slots n=Some h /\ AttachmentPin.dataset h=id /\ AttachmentPin.inode h=n /\
 HandleSession.birth (AttachmentPin.token h)=epoch /\ get store (HandleSession.serial (AttachmentPin.token h))=Some v /\ query id n v=Some r.
Proof. intros Hist InSlots;unfold observed;destruct (AttachmentPin.admitted _ _ _ _ _ _ _ _) as [[h v]|] eqn:A;try discriminate.
 apply AttachmentPin.selected in A as (W&S&D&I&T&V); apply (HandleSession.token_identity _ _ _ Hist _ (InSlots h S)) in T.
 rewrite D,I;intro R;exists h,v;repeat split;auto. Qed.
Theorem no_crossed_observation h : slots n=Some h -> (AttachmentPin.dataset h<>id \/ AttachmentPin.inode h<>n) ->
 observed true=None /\ observed (AttachmentPin.writer_after (AttachmentPin.admit id n slots true))=None.
Proof. intros S Bad. pose proof (AttachmentPin.wrong_index id n slots h S Bad) as A. unfold observed,AttachmentPin.admitted;rewrite A;split;reflexivity. Qed.
End Observe.
