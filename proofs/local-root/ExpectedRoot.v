(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool Strings.String.

(* The selected tip and verified catalog are supplied under exclusive custody.
   Expectations confirm that tip; they do not participate in root selection. *)
Definition unless_with {O D R} (pick:O -> R -> (D -> R) -> R)
  (yes:R) (equal:D->D->R) want tip := pick want yes (fun d=>equal d tip).
Section Admission.
Context {Digest Disk:Type} (same:Digest->Digest->bool).
Hypothesis equality : forall d e, same d e = true <-> d=e.
Definition matches := unless_with (fun x z f=>match x with None=>z | Some d=>f d end) true same.
Lemma matches_exact want tip : matches want tip=true <-> want=None \/ want=Some tip.
Proof. destruct want as [d|];cbn [matches unless_with];[rewrite equality|];intuition congruence. Qed.
Definition admit floor want (selected:option(nat*Digest)) := match selected with
 | Some(g,d)=>(floor<=?g) && matches want d | None=>false end.
Lemma admits_only_selected floor want selected : admit floor want selected=true <->
 exists g d, selected=Some(g,d) /\ floor<=g /\ (want=None \/ want=Some d).
Proof. destruct selected as [[g d]|];cbn.
 - rewrite andb_true_iff,Nat.leb_le,matches_exact;split.
   + intros [G D];exists g,d;auto.
   + intros [g' [d' [[= <- <-] H]]];exact H.
 - split;[discriminate|intros [g [d [X _]]];discriminate]. Qed.
(* Giving the guarded continuation custody makes the refusal state explicit;
   admitted does not imply the separate catalog and takeover checks will pass. *)
Definition guarded floor want selected (before:Disk) (proceed:Disk->Disk) :=
 if admit floor want selected then (true,proceed before) else (false,before).
Theorem stale_no_takeover floor wanted selected g (before:Disk) proceed : wanted<>selected ->
 guarded floor (Some wanted) (Some(g,selected)) before proceed=(false,before).
Proof. intro different; unfold guarded;destruct (admit _ _ _) eqn:E;auto.
 apply admits_only_selected in E as (g' & d' & [= _ <-] & _ & [H|H]);congruence. Qed.
End Admission.

(* Instantiate the same optional comparison with Rust's Option::is_none_or. *)
Local Open Scope string_scope.
Definition code := unless_with (fun opt _ f => opt ++ ".is_none_or(|d| " ++ f "d" ++ ")") "true"
 (fun a b=>a++" == "++b) "self.expected_digest" "selected.digest".
Set Printing Width 1000.
Redirect "expected-root" Eval vm_compute in code.
