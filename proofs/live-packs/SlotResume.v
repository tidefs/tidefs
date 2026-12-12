(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia Strings.String.
Import ListNotations.
(* same = exact writer incarnation, root stamp, frontier and open-pin serial.
   Consuming any prefix slot without changing the root invalidates the mark. *)
Inductive check := SameCut | Unspent | Reusable.
Definition checks := [SameCut;Unspent;Reusable].
Definition allowed (f:check->bool) := forallb f checks.
Lemma resumed_exact f : allowed f=true <-> forall c,f c=true.
Proof. unfold allowed; rewrite forallb_forall; split; intros H c; [apply H;destruct c;simpl;auto|auto]. Qed.
(* Applying a finite slice of a verified free-slot scan never tests more than
   the dispatch budget; a stopped scan cannot grant a partial result. *)
Definition advance (remaining budget:nat) := Nat.min remaining budget.
Lemma bounded r b : advance r b <= b /\ advance r b <= r.
Proof. unfold advance;lia. Qed.
Inductive installation := Valid | Complete.
Definition installation_checks := [Valid;Complete].
Definition gate (valid complete:bool) := forallb (fun c=>match c with Valid=>valid|Complete=>complete end) installation_checks.
Definition grant {A} (f:check->bool) (finished:bool) (candidates:list A) :=
 if gate (allowed f) finished then candidates else [].
Lemma published {A} f done xs (x:A) : In x (grant f done xs) -> done=true /\ (forall c,f c=true) /\ In x xs.
Proof. unfold grant,gate; destruct (allowed f) eqn:E,done;simpl;try tauto. pose proof ((proj1 (resumed_exact f)) E) as H;auto. Qed.
Local Open Scope string_scope.
Definition nm c:=match c with SameCut=>"same"|Unspent=>"unspent"|Reusable=>"reusable" end.
Set Printing Width 1000000.
Redirect "slot_resume" Eval vm_compute in (concat " && " (map nm checks)).
Definition and_expr := concat " && " (map (fun c=>match c with Valid=>"valid"|Complete=>"complete" end) installation_checks).
Redirect "slot_install" Eval vm_compute in and_expr.

(* Below the guest ABI, only exact whole-operation NoSpace may offer a mark.
   IOERR alone loses the distinction between space and integrity failure;
   a pressure signal never changes the guest reply or replays its request. *)
Inductive storage := Committed | OutOfSpace | OtherError.
Definition pressure_cause r := match r with OutOfSpace=>true|_=>false end.
Definition offer r mark := pressure_cause r && mark.
Definition failed r := match r with Committed=>false|_=>true end.
Theorem offer_exact r mark : offer r mark=true <-> r=OutOfSpace /\ mark=true.
Proof. destruct r, mark; simpl; intuition discriminate. Qed.
Theorem guest_error_is_not_a_reclaim_request : failed OutOfSpace=failed OtherError /\ offer OutOfSpace true <> offer OtherError true.
Proof. split;discriminate || reflexivity. Qed.
Definition cause_pattern r := match r with Committed=>"Ok(_)" | OutOfSpace=>"Err(Error::NoSpace)" | OtherError=>"Err(_)" end.
Definition cause_rust := concat " | " (map cause_pattern (filter pressure_cause [Committed;OutOfSpace;OtherError])).
Redirect "pressure_cause" Eval vm_compute in ("matches!(result, " ++ cause_rust ++ ")").

(* A quota refusal can finish after the root has advanced. Its private
   staging plan can be discarded, but not a placement on the live owner. *)
Definition can_change_placement (same_root : bool) := same_root.
Definition apply_refusal (same_root : bool) (old proposed : nat) :=
  if can_change_placement same_root then proposed else old.
Theorem stale_refusal_keeps_installed old proposed :
  apply_refusal false old proposed = old.
Proof. reflexivity. Qed.
Theorem current_refusal_preserves_policy old proposed :
  apply_refusal true old proposed = proposed.
Proof. reflexivity. Qed.
Definition capacity_cut_rust :=
  if can_change_placement true && negb (can_change_placement false)
  then "same_root" else "false".
Redirect "pack_capacity_cut" Eval vm_compute in capacity_cut_rust.

(* Exact placement identities stand for already admitted pack rows. A
   disjoint failed allocation is not evidence against any of those rows. *)
Definition growth_refusal (resident current failed : list (nat * nat)) :=
  resident <> [] /\ incl resident current /\
  (forall ordinal frame replacement, In (ordinal, frame) resident ->
    ~ In (ordinal, replacement) failed).

Theorem growth_refusal_allows_an_earlier_hole ordinal later frame added :
  ordinal < later ->
  growth_refusal [(later, frame)] [(ordinal, added); (later, frame)] [(ordinal, added)].
Proof.
  intros Earlier. unfold growth_refusal, incl. simpl.
  split; [discriminate|]. split; [intuition|].
  intros q f r [Resident | []] [Failed | []].
  inversion Resident; inversion Failed; subst; lia.
Qed.

Theorem rebuilding_a_resident_is_not_growth resident current failed ordinal frame replacement :
  In (ordinal, frame) resident -> In (ordinal, replacement) failed ->
  ~ growth_refusal resident current failed.
Proof. intros H F [_ [_ D]]. exact (D _ _ _ H F). Qed.

Print Assumptions growth_refusal_allows_an_earlier_hole.
Print Assumptions rebuilding_a_resident_is_not_growth.
