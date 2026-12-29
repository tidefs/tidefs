(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List Arith.
(* Equality includes the import, dataset, selected root, rotation cursor,
   exact payload/receipt births and active policy. A read grants no write. *)
Section Maintenance.
  Context {View : Type}.
  Variable same : forall a b : View, {a=b}+{a<>b}.
  Inductive reply := Busy | Unknown | Terminal (valid : bool).
  Definition accept (selected current : View) (r : reply) (live : bool) :=
    match r with
    | Terminal true => if same selected current then live else false
    | _ => false
    end.
  Theorem current_only a b r live : accept a b r live = true ->
    a = b /\ r = Terminal true /\ live = true.
  Proof.
    destruct r as [| |[]]; simpl; try discriminate.
    destruct (same a b); intuition discriminate.
  Qed.
  Definition release_pin (r : reply) :=
    match r with Unknown => false | _ => true end.
  Theorem uncertain_keeps_pin a b live : release_pin Unknown = false /\
    accept a b Unknown live = false.
  Proof. split; reflexivity. Qed.
End Maintenance.

(* Even a terminal observation re-enters the existing owner protocol. No
   observation discharges protection or a publication barrier on its own. *)
Inductive operation := Scrub | Repair | Trim | Rebalance.
Inductive decision := Reject | Report | CompareSource | Protect | PlanCopy.
Definition route (op : operation) (joined current policy : bool) : decision :=
  if joined && current && policy then
    match op with
    | Scrub => Report | Repair => CompareSource
    | Trim => Protect | Rebalance => PlanCopy
    end
  else Reject.
Theorem no_stale_adoption op joined policy : route op joined false policy = Reject.
Proof. destruct joined; reflexivity. Qed.
Theorem rotation_requires_terminal_and_policy op joined current policy :
  route op joined current policy <> Reject -> joined = true /\ current = true /\ policy = true.
Proof. destruct joined, current, policy; simpl; intuition. Qed.

(* One offer may contain two ordered positions on the same pinned member.
   Batching changes neither the first receipt's role nor the second
   receipt's requirement. The size bound counts both complete frames. *)
Module PositionedReadback.
From Stdlib Require Import Arith Lia.
Definition gather body after limit := (body + after <=? limit).
Definition report before body after current := before && body && after && current.
Lemma gathered_pair_fits body after limit :
  gather body after limit = true -> body + after <= limit.
Proof. unfold gather; apply Nat.leb_le. Qed.
Lemma reread_still_required before body current : report before body false current = false.
Proof. destruct before, body; reflexivity. Qed.
Lemma valid_frame_pair_is_not_publication current :
  route Repair (report true true true current) current true <> PlanCopy.
Proof. destruct current; discriminate. Qed.

(* Two records may use a single pin. Each requires its own current birth
   after owner rejoin; ineligible pairs may use the single-record path. *)
Definition adopt_pair first second same_root := first && second && same_root.
Lemma pair_requires_both_births first second same_root :
  adopt_pair first second same_root = true ->
  first = true /\ second = true /\ same_root = true.
Proof. destruct first, second, same_root; simpl; intuition discriminate. Qed.

Definition may_post now deadline := now <? deadline.
Lemma no_new_post_after_deadline now deadline :
  deadline <= now -> may_post now deadline = false.
Proof. unfold may_post; apply Nat.ltb_ge. Qed.
End PositionedReadback.

(* The detached repair observation has exactly two independent target
   outcomes. Busy/transport uncertainty is not a target diagnostic. The
   owner must rematch the exact placement and reapply mounted authority. *)
Module MirrorObservation.
Inductive target := Clean | Corrupt | Unreadable | Refused.
Definition verified t := match t with Refused => false | _ => true end.
Definition accepts left right bound mounted :=
  verified left && verified right && bound && mounted.
Lemma refusal_is_not_a_bad_copy right bound mounted :
  accepts Refused right bound mounted = false.
Proof. reflexivity. Qed.
Lemma stale_placement_refuses left right mounted :
  accepts left right false mounted = false.
Proof. destruct left, right; reflexivity. Qed.
Lemma refresh_does_not_authorize_mutation left right bound :
  accepts left right bound false = false.
Proof. destruct left, right, bound; reflexivity. Qed.
End MirrorObservation.

(* The detached envelope reader can supply only an inline walk. A paged
   root goes straight to the existing owner path; an unknown encoding is
   not a successful inline observation. Neither path grants retirement. *)
Module InlineMaintenanceEnvelope.
Definition detached (requires_pages : bool) := negb requires_pages.
Definition adopt requires_pages inline authenticated current :=
  detached requires_pages && inline && authenticated && current.
Lemma paged_has_no_detached_offer : detached true = false.
Proof. reflexivity. Qed.
Lemma unattested_envelope_cannot_be_adopted pages inline current :
  adopt pages inline false current = false.
Proof. destruct pages, inline; reflexivity. Qed.
Lemma noninline_is_not_success pages authenticated current :
  adopt pages false authenticated current = false.
Proof. destruct pages; reflexivity. Qed.
End InlineMaintenanceEnvelope.

(* A source read consumes no destination authority. Only the same plan
   may consume it, after rejoining the canonical root and the raw frontier.
   The existing installer still establishes destination exclusivity. *)
Module RepackReadHandoff.
Definition consume terminal exact_plan current_root current_frontier destination :=
  terminal && exact_plan && current_root && current_frontier && destination.
Lemma lost_read_cannot_install plan root frontier destination :
  consume false plan root frontier destination = false.
Proof. reflexivity. Qed.
Lemma changed_frontier_cannot_install terminal plan root destination :
  consume terminal plan root false destination = false.
Proof. destruct terminal, plan, root; reflexivity. Qed.
Lemma source_read_is_not_a_destination_grant terminal plan root frontier :
  consume terminal plan root frontier false = false.
Proof. destruct terminal, plan, root, frontier; reflexivity. Qed.
End RepackReadHandoff.

(* Relocate borrows the captured payload and changes only the frame tags.
   A short stage is known to affect only the reserved destination. No
   provider reply selects it; the original owner still verifies readback. *)
Module RepackDestination.
Definition frame (pre body post : list nat) := pre ++ body ++ post.
Lemma framed_payload_unchanged pre body post :
  firstn (length body) (skipn (length pre) (frame pre body post)) = body.
Proof. unfold frame. rewrite skipn_app, skipn_all, Nat.sub_diag. simpl.
  rewrite firstn_app, firstn_all, Nat.sub_diag. simpl. apply app_nil_r. Qed.

Inductive result := NotPosted | Short | Unknown | Done.
Definition select r original readback :=
  match r with Done => original && readback | _ => false end.
Lemma unknown_cannot_select original readback : select Unknown original readback = false.
Proof. reflexivity. Qed.
Lemma short_cannot_select original readback : select Short original readback = false.
Proof. reflexivity. Qed.
Lemma terminal_needs_readback original : select Done original false = false.
Proof. destruct original; reflexivity. Qed.
End RepackDestination.

(* Refill and relocation can both reuse a header that still belongs to
   the old inventory. A first selector alone can change crash recovery but
   is insufficient to make the old record expendable. *)
Module WindowHandoff.
Inductive Header := Zero | Foreign | Successor.
Inductive Choice := Original | First | Both.
Definition permitted h := match h with Successor => false | _ => true end.
Definition recovery h c :=
  match c with Original => false | _ => permitted h end.
Definition clear h c :=
  match h, c with Foreign, Both => true | _, _ => false end.
Definition expose h c selectors receipt zero current :=
  match c with
  | Both => permitted h && selectors && receipt && zero && current
  | _ => false
  end.
Lemma clear_requires_pair h c : clear h c = true ->
  h = Foreign /\ c = Both /\ recovery h c = true.
Proof. destruct h, c; simpl; intuition discriminate. Qed.
Lemma first_retains_bytes h : clear h First = false /\ recovery h First = permitted h.
Proof. destruct h; auto. Qed.
Lemma no_exposure_without_verified_pair h c s r z l :
  expose h c s r z l = true ->
  c = Both /\ h <> Successor /\ s = true /\ r = true /\ z = true /\ l = true.
Proof.
  destruct c; simpl; try discriminate. rewrite !andb_true_iff.
  destruct h; simpl; intuition discriminate.
Qed.
Lemma no_stop_over_successor c s r z l :
  clear Successor c = false /\ expose Successor c s r z l = false.
Proof. destruct c; auto. Qed.
End WindowHandoff.
Print Assumptions WindowHandoff.clear_requires_pair.
Print Assumptions WindowHandoff.first_retains_bytes.
Print Assumptions WindowHandoff.no_exposure_without_verified_pair.
Print Assumptions WindowHandoff.no_stop_over_successor.
