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

(* Exhausting the prefix is enough to finish a pressure walk, but it does
   not fund a pack transaction. Only an exact, unspent cut with the full
   append deficit can install a grant for the metadata successor. The owner
   lock covers installation, repeated metadata admission, and publication. *)
Definition pack_metadata_grant valid full := valid && full.
Theorem pack_metadata_grant_funds_successor valid frames suffix granted :
  pack_metadata_grant valid (Nat.eqb granted (frames - suffix)) = true ->
  valid = true /\ frames <= suffix + granted.
Proof.
  unfold pack_metadata_grant. rewrite andb_true_iff, Nat.eqb_eq.
  intros [V G]; split; [exact V|lia].
Qed.
Theorem pack_metadata_no_partial_grant valid : pack_metadata_grant valid false = false.
Proof. apply andb_false_r. Qed.
Print Assumptions pack_metadata_grant_funds_successor.
Print Assumptions pack_metadata_no_partial_grant.
Redirect "pack_metadata_grant" Eval vm_compute in (concat " && " ["valid"; "full"]).

(* A pack dispatch holds the owner lock. On success it has advanced the
   root, so a queued pressure walk was captured against an earlier root.
   A blocked or failed dispatch alone does not imply this. *)
Definition after_pack {A} (published : bool) (pending : option A) :=
  if published then None else pending.

Theorem publication_retires_stale_walk (queued before after : nat) :
  queued <= before -> before < after ->
  queued <> after /\ after_pack true (Some queued) = None.
Proof. split; [lia | reflexivity]. Qed.

Theorem no_publication_keeps_walk {A} (pending : option A) :
  after_pack false pending = pending.
Proof. reflexivity. Qed.

Print Assumptions publication_retires_stale_walk.
Print Assumptions no_publication_keeps_walk.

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

(* Keeping the old placement for frame-by-frame local reads does not
   advance its root or complete the new plan. A mirror from the old cut
   still requires that exact root; the failed batch cannot supply a receipt. *)
Definition keep_local_growth (resident : list (nat * nat)) installed_root live_root growth :=
  if negb (Nat.eqb installed_root live_root) && growth
  then Some (installed_root, resident) else None.

Theorem retained_growth_does_not_authorize_mirroring resident current failed old live growth kept :
  (growth = true -> growth_refusal resident current failed) ->
  keep_local_growth resident old live growth = Some kept ->
  fst kept <> live /\ snd kept = resident /\ growth_refusal resident current failed.
Proof.
  intros G. unfold keep_local_growth.
  destruct (negb (Nat.eqb old live) && growth) eqn:E; [|discriminate]. intros [= <-].
  apply andb_true_iff in E as [Different Growth].
  apply negb_true_iff, Nat.eqb_neq in Different. auto.
Qed.
Print Assumptions retained_growth_does_not_authorize_mirroring.

(* The accepted prefix owns whole checked pack receipts. A refusal supplies
   no rows. The live owner must still allow the exact cut after the charge
   check. The installed prefix cannot stand in for a complete copy. *)
Definition first_prefix {A} absent same_cut charges (accepted suffix : list A) :=
  if absent && same_cut && charges then
    match accepted, suffix with
    | _ :: _, _ :: _ => Some accepted
    | _, _ => None
    end
  else None.

Theorem first_prefix_is_accepted A absent same_cut charges (accepted suffix resident : list A) :
  first_prefix absent same_cut charges accepted suffix = Some resident ->
  absent = true /\ same_cut = true /\ charges = true /\
  resident = accepted /\ suffix <> [] /\ incl resident (accepted ++ suffix).
Proof.
  unfold first_prefix. destruct (absent && same_cut && charges) eqn:E; [|discriminate].
  apply andb_true_iff in E as [E C]. apply andb_true_iff in E as [A0 S].
  destruct accepted, suffix; try discriminate. intros [= <-].
  repeat split; try discriminate; auto. intros x H. apply in_or_app; auto.
Qed.

Theorem stale_or_uncharged_first_prefix_cannot_install A absent (accepted suffix : list A) :
  first_prefix absent false true accepted suffix = None /\
  first_prefix absent true false accepted suffix = None.
Proof. now destruct absent. Qed.

Print Assumptions first_prefix_is_accepted.
Print Assumptions stale_or_uncharged_first_prefix_cannot_install.
