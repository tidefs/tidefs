(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool Strings.String.
Require TakeoverReceipt HeldBarrier.
(* tip and prior (newest first) come from the elected chain of one scan;
   sector decoding, scan election and graph validation are input boundaries. *)
Definition tip_with {A} (both:A->A->A) (same mirrored:A) := both same mirrored.
Section Scan.
Context {Root Record:Type} (root:Record->Root)
 (eqr:forall a b:Root,{a=b}+{a<>b}) (eqd:forall a b:Record,{a=b}+{a<>b}).
Variables (p b:Root->option Record).
Definition mirrored r := TakeoverReceipt.matches_record eqr
 (option_map root (TakeoverReceipt.mirror eqd (p r) (b r))) r.
Definition copies r := exists a,p r=Some a /\ b r=Some a /\ root a=r.
Lemma mirror_exact r : mirrored r=true <-> copies r.
Proof. unfold mirrored,copies;rewrite TakeoverReceipt.matches_exact.
 destruct (TakeoverReceipt.mirror eqd (p r) (b r)) as [a|] eqn:M;cbn.
 - apply TakeoverReceipt.mirror_exact in M as [P B];rewrite P,B;split.
   + intros [= E];exists a;auto.
   + intros (v&[= <-]&_&->);reflexivity.
 - split;[discriminate|intros (v&P&B&_)];exfalso.
   pose proof (proj2 (TakeoverReceipt.mirror_exact eqd _ _ v) (conj P B)) as H;congruence. Qed.
Definition tip_ok held tip := tip_with andb (if eqr tip held then true else false) (mirrored tip).
Theorem tip_exact held tip : tip_ok held tip=true <-> tip=held /\ copies tip.
Proof. unfold tip_ok,tip_with;rewrite andb_true_iff,mirror_exact;destruct (eqr tip held);intuition congruence. Qed.
Definition prior_with {A B C} (all:A->B->C) (mirror:A) (prior:B) := all mirror prior.
Definition prior_ok := prior_with (@forallb Root) mirrored.
Theorem prior_exact prior : prior_ok prior=true <-> forall r,In r prior->copies r.
Proof. unfold prior_ok,prior_with;rewrite forallb_forall;setoid_rewrite mirror_exact;reflexivity. Qed.
Definition chain held tip prior := tip_ok held tip && prior_ok prior.
Theorem chain_exact held tip prior : chain held tip prior=true <-> tip=held /\ copies tip /\ forall r,In r prior->copies r.
Proof. unfold chain;rewrite andb_true_iff,tip_exact,prior_exact;tauto. Qed.
Theorem missing_prior held tip prior r : In r prior -> (p r=None \/ b r=None) -> chain held tip prior=false.
Proof. intros I M;destruct (chain held tip prior) eqn:C;auto;apply chain_exact in C as (_&_&C);destruct (C r I) as (v&P&B&_);intuition congruence. Qed.
End Scan.
(* The elected redo scan supplies only the retained tip and predecessor.
   A backup observation is true only after reading every bound sector and
   checking its digest. Bytes from the arena cannot confirm that copy. *)
Definition redo_bodies_with {A B C} (all:A->B->C) (check:A) (retained:B) :=
 all check retained.
Definition redo_bodies {R:Type} (exact:R->bool) :=
 redo_bodies_with (@forallb R) exact.
Theorem redo_bodies_exact {R:Type} (exact:R->bool) retained :
 redo_bodies exact retained = true <-> forall r, In r retained -> exact r = true.
Proof. apply forallb_forall. Qed.
Theorem damaged_retained_redo_refuses {R:Type} (exact:R->bool) retained r :
 In r retained -> exact r = false -> redo_bodies exact retained = false.
Proof.
 intros I F. destruct (redo_bodies exact retained) eqn:B; auto.
 apply redo_bodies_exact with (r:=r) in B; congruence.
Qed.
(* A live fold can age out the old predecessor. Both sources must still
   authenticate while custody is exclusive, before any successor store. *)
Definition live_fold_with {A B C} (then_check:A->B->C) chain intent := then_check chain intent.
Theorem live_fold_sources_exact chain intent :
 live_fold_with andb chain intent = true <-> chain = true /\ intent = true.
Proof. apply andb_true_iff. Qed.
Definition live_fold {E R} (chain: E+unit) (intent:unit->E+unit) (publish:unit->E+R) :=
 match live_fold_with (fun a b=>match a with inl e=>inl e|inr _=>b tt end) chain intent with
 | inl e=>inl e
 | inr _=>publish tt
 end.
Theorem live_fold_receipt_exact {E R} chain intent publish (r:R) :
 @live_fold E R chain intent publish = inr r <->
 chain = inr tt /\ intent tt = inr tt /\ publish tt = inr r.
Proof.
 unfold live_fold,live_fold_with; destruct chain as [e|[]]; [intuition discriminate|].
 destruct (intent tt) as [e|[]]; intuition discriminate.
Qed.
Theorem failed_live_fold_does_not_publish {E R} chain intent publish (e:E) :
 (chain = inl e \/ chain = inr tt /\ intent tt = inl e) ->
 @live_fold E R chain intent publish = inl e.
Proof. unfold live_fold,live_fold_with; intros [->|[-> ->]]; reflexivity. Qed.
(* Cold import has already recovered the redo and scanned the prefix.
   A live edit checks the exact held chain on the scan used for its graph. *)
Definition volume_source_with {A B:Type} (choose:A->B->B->B) cold tip chain :=
 choose cold tip chain.
Definition volume_source := volume_source_with (fun (cold tip chain:bool) =>
 if cold then tip else chain).
Theorem live_volume_source_needs_chain tip chain :
 volume_source false tip chain = true <-> chain = true.
Proof. reflexivity. Qed.
Theorem cold_volume_source_uses_recovered_tip tip chain :
 volume_source true tip chain = true <-> tip = true.
Proof. reflexivity. Qed.
(* The caller has exclusive custody and no in-flight or uncertain work.
   Only a plain local software volume may reuse its already stable writes. *)
Definition needs_sync_with {A:Type} (any : A -> A -> A) volume_other clocked external :=
 any (any volume_other clocked) external.
Definition needs_sync volume clocked plain_local :=
 needs_sync_with orb (negb volume) clocked (negb plain_local).
Theorem no_extra_sync_exact volume clocked plain_local :
 needs_sync volume clocked plain_local = false <->
 volume = true /\ clocked = false /\ plain_local = true.
Proof. destruct volume, clocked, plain_local; simpl; intuition discriminate. Qed.
Local Open Scope string_scope.
Definition prior_code := prior_with (fun f rs=>rs++".all(|r| "++f++"(r))") "self.mirrored" "self.roots.iter().rev().skip(1)".
Definition tip_code := tip_with (fun a b=>a++" && "++b) "self.tip.root == held" "self.mirrored(&self.tip.root)".
Definition sync_code := "if " ++ needs_sync_with (fun a b=>a++" || "++b)
 "!volume" "self.port.is_some()" "!plain_local" ++ " { self.reader().file.sync_all()?; }".
Definition redo_bodies_code := redo_bodies_with
 (fun check retained=>retained++".iter().try_for_each(|copy| "++check++"(copy))")
 "confirm" "self.kept".
Definition volume_source_code := volume_source_with
 (fun cold tip chain=>"if "++cold++" { "++tip++" } else { "++chain++" }")
 "reader.replay_frames" "scan.held_tip(held)" "scan.held_chain(reader, held)".
Definition body := HeldBarrier.steps (D:=unit) (V:=string) (A:=string)
 (fun k=>"self.settle_held(volume)?; "++k tt)
 (fun _ k=>"let view = self.checked_pool_view(|scan, held| scan.held_chain(self.reader(), held))?; "++k "view")
 (fun v next=>"validate(&"++v++")?; "++next) (fun v=>"Ok("++v++".stamp())").
Definition barrier := "{ self.require_writer()?; let result = (|| { "++body++" })(); result.inspect_err(|_| self.fence()) }".
Set Printing Width 2000.
Redirect "held-needs-sync" Eval vm_compute in sync_code.
Redirect "held-priors" Eval vm_compute in prior_code.
Redirect "held-tip" Eval vm_compute in tip_code.
Redirect "held-redo-bodies" Eval vm_compute in redo_bodies_code.
Redirect "volume-edit-source" Eval vm_compute in volume_source_code.
Redirect "joined-barrier" Eval vm_compute in barrier.
