(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool Arith.PeanoNat.
Import ListNotations.
(* Inputs are records from a completed scan. Full record equality, the parity
   index and assembly of a record from the writer's head are the bindings. *)
Inductive copy_check := PriorCopy | TipCopy.
Definition copies := [PriorCopy; TipCopy].
Section Projection.
Context {R:Type} (same:R->R->bool) (equality:forall a b, same a b=true <-> a=b).
Variable mirror:R->option R.
Definition has r := match mirror r with Some a=>same a r | None=>false end.
Definition at_copy p t c := match c with PriorCopy=>has p | TipCopy=>has t end.
Definition mirrored p t := forallb (at_copy p t) copies.
Lemma has_exact r : has r=true <-> mirror r=Some r.
Proof. unfold has;destruct (mirror r);[rewrite equality;intuition congruence|intuition discriminate]. Qed.
Lemma mirrored_exact p t : mirrored p t=true <-> mirror p=Some p /\ mirror t=Some t.
Proof. unfold mirrored,copies;cbn [forallb at_copy];rewrite andb_true_r,andb_true_iff,!has_exact;reflexivity. Qed.
Variable wanted:R->R.
Definition held_pair rs := match rs with [p;t]=>if same t (wanted p) && mirrored p (wanted p) then Some(p,t) else None | _=>None end.
Theorem held_exact rs p t : held_pair rs=Some(p,t) <-> rs=[p;t] /\ t=wanted p /\ mirror p=Some p /\ mirror t=Some t.
Proof. destruct rs as [|a [|b [|c rest]]];cbn [held_pair];try (split;intros H;[discriminate|destruct H as [H _];discriminate]).
 destruct (same b (wanted a) && mirrored a (wanted a)) eqn:B.
 - apply andb_true_iff in B as [E M];apply equality in E;apply mirrored_exact in M;subst b;split;[intros [= <- <-];tauto|intros [[= <- <-] _];reflexivity].
 - split;[discriminate|intros [[= <- <-] [-> [A C]]];rewrite (proj2 (equality _ _) eq_refl),(proj2 (mirrored_exact _ _) (conj A C)) in B;discriminate]. Qed.
(* The owner of a newly formatted member holds a singleton, not a pair.
   The head supplies its exact record including the zero parent. The scan
   has already established that a singleton can only be generation one. *)
Definition owner_tip (first:bool) (genesis:R) rs := if first then
 match rs with [r]=>if same r genesis && has genesis then Some r else None | _=>None end
 else option_map snd (held_pair rs).
Theorem genesis_exact genesis rs t : owner_tip true genesis rs=Some t <->
 rs=[t] /\ t=genesis /\ mirror t=Some t.
Proof. destruct rs as [|a [|b rest]]; cbn [owner_tip];try (split;[discriminate|intros [H _];discriminate]).
 destruct (same a genesis && has genesis) eqn:C.
 - apply andb_true_iff in C as [E H];apply equality in E;subst a;apply has_exact in H;intuition congruence.
 - split;[discriminate|]. intros [[= ->] [-> H]]. rewrite (proj2 (equality _ _) eq_refl),(proj2 (has_exact _) H) in C;discriminate. Qed.
Theorem successor_exact genesis rs t : owner_tip false genesis rs=Some t <-> exists p, rs=[p;t] /\ t=wanted p /\ mirror p=Some p /\ mirror t=Some t.
Proof. cbn [owner_tip]. destruct (held_pair rs) as [[p q]|] eqn:C; cbn; split.
 - intros [= <-];exists p;now apply held_exact.
 - intros [r OK];apply held_exact in OK;congruence.
 - discriminate.
 - intros [r OK];apply held_exact in OK;congruence. Qed.
End Projection.

(* Read through the writer's own reader, at its head's floor, and check the
   exact head against the mirrors from that read. No graph walk or barrier. *)
Definition probe {H F Scan A} (floor:H->F) (read:F->Scan) (check:Scan->H->A) (h:H) :=
 check (read (floor h)) h.
Section HeldObservation.
Context {H F R:Type} (floor:H->F) (read:F->option(list R*(R->option R)))
 (same:R->R->bool) (equality:forall x y,same x y=true <-> x=y) (wanted:H->R->R).
Definition observed (head:option H) := match head with None=>None | Some h=>
 probe floor read (fun scan key=>match scan with None=>None | Some(rs,mirror)=>
 option_map snd (held_pair same mirror (wanted key) rs) end) h end.
Theorem observed_exact head tip : observed head=Some tip <-> exists h prior mirror,
 head=Some h /\ read (floor h)=Some([prior;tip],mirror) /\ tip=wanted h prior /\
 mirror prior=Some prior /\ mirror tip=Some tip.
Proof. split.
 - destruct head as [h|];[unfold observed,probe|discriminate].
   destruct (read (floor h)) as [[rs m]|] eqn:S;[|discriminate].
   destruct (held_pair same m (wanted h) rs) as [[p t]|] eqn:E;[|discriminate].
   intros [= <-]. apply (held_exact _ equality) in E as (-> & A & B & C).
   exists h,p,m;auto.
 - intros (h&p&m&->&S&W&P&T). unfold observed,probe;rewrite S.
   rewrite (proj2 (held_exact _ equality _ _ _ _ _) (conj eq_refl (conj W (conj P T))));reflexivity. Qed.
End HeldObservation.

(* The caller holds a prior recovered root, not its grandparent's digest. *)
Section Publication.
Context {R H:Type} (head:R->H) (eqh:H->H->bool) (eqh_exact:forall x y,eqh x y=true <-> x=y).
Definition after (pair:option(R*R)) prior := match pair with
 | Some(p,t)=>if eqh (head p) prior then Some(head t) else None | None=>None end.
Lemma after_exact pair prior tip : after pair prior=Some tip <-> exists p t,pair=Some(p,t) /\ head p=prior /\ head t=tip.
Proof. unfold after;destruct pair as [[p t]|];[destruct (eqh (head p) prior) eqn:E|];
 split;try discriminate;try (intros (a&b&K&A&B);inversion K;subst;try discriminate;rewrite (proj2 (eqh_exact _ _) eq_refl) in E;discriminate).
 - intros [= <-];exists p,t;apply eqh_exact in E;auto.
 - intros (a&b&[= <- <-]&A&B);now rewrite B. Qed.
End Publication.

(* Graph recovery returns the selected root's view and authenticated frontier.
   The writer's own append cursor must agree; offline recovery has no cursor. *)
Definition cursor_reply {V:Type} (agrees:bool) (v:V) := if agrees then Some v else None.
Definition at_cursor {V:Type} (want:nat) (result:option(V*nat)) := match result with
 | Some(v,n)=>cursor_reply (Nat.eqb n want) v | None=>None end.
Theorem cursor_exact {V} n result (v:V) : at_cursor n result=Some v <-> result=Some(v,n).
Proof. destruct result as [[w m]|]; cbn [at_cursor]; [destruct (PeanoNat.Nat.eqb_spec m n)|]; cbn [cursor_reply]; intuition congruence. Qed.
