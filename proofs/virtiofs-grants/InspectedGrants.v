(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith.
Require Import InspectedDataset DatasetSelection FileGrants.
Import ListNotations.
Section Worker.
Context {Digest Id F V:Type} (same:Digest->Digest->bool).
Hypothesis equality : forall d e, same d e=true <-> d=e.
(* The supervisor supplies a nonempty grant list and an exact root. Bind the
   unchanged mask to the filesystem selected from that verified root. *)
Definition activate (ready:bool) (floor:nat) (ops:list FileGrants.op) (want:Digest)
 (verified:option (@view Digest Id F V)) id :=
 match ops with []=>None | _::_ => if ready then
 option_map (fun r=>(FileGrants.grants ops,r))
  (inspected same floor (Some want) verified (fun c=>mount Edit (option_map for_filesystem (c id)))) else None end.
Theorem activation_exact ready floor ops want verified id mask obj :
 activate ready floor ops want verified id=Some(mask,([StartTakeover],Allow obj)) <->
 ready=true /\ ops<>[] /\ mask=FileGrants.grants ops /\ exists g c,
 verified=Some((g,want),c) /\ floor<=g /\ c id=Some(Filesystem false obj).
Proof. destruct ops as [|o rest];[simpl;intuition congruence|]. destruct ready;[|simpl;intuition congruence].
 unfold activate. split.
 - destruct (inspected _ _ _ _ _) as [r|] eqn:E;cbn;[|discriminate]. intros [= <- ->].
   apply (proj1 (mount_exact same equality _ _ _ _ Edit _)) in E as (g & e & c & Vv & G & [H|H] & Fv);[discriminate|injection H as <-]. repeat split;try discriminate;eauto 6.
 - intros (_ & _ & -> & g & c & Vv & G & Fv).
   assert (E:inspected same floor (Some want) verified (fun c=>mount Edit (option_map for_filesystem (c id)))=Some([StartTakeover],Allow obj)) by (apply (proj2 (mount_exact same equality _ _ _ _ Edit _));eauto 9). now rewrite E.
Qed.
Theorem active_permits_exact ready floor ops want verified id mask obj op :
 activate ready floor ops want verified id=Some(mask,([StartTakeover],Allow obj)) ->
 (FileGrants.permits mask (FileGrants.bit op)=true <-> In op ops).
Proof. intro H;apply activation_exact in H as (_ & _ & -> & _);apply FileGrants.operation_exact. Qed.
Theorem stale_inactive ready floor ops want g d (c:@catalog Id F V) id : want<>d ->
 activate ready floor ops want (Some((g,d),c)) id=None.
Proof. intros H;destruct ops,ready;cbn [activate inspected];auto.
 destruct (ExpectedRoot.admit _ _ _ _) eqn:E;auto. apply (ExpectedRoot.admits_only_selected same equality) in E as (? & ? & [= <- <-] & _ & [DW|DW]);congruence. Qed.
End Worker.
