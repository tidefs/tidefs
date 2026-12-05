(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Bool.Bool Lia.
Import ListNotations.

(* True means an allocated data frame (regardless of its contents); false a
   hole descriptor. Runs have a logical width, not a physical media address. *)
Definition runs := list (bool * nat).
Fixpoint ending (base:nat) (rs:runs) := match rs with [] => base | (_,w)::cs => ending (base+w) cs end.
Fixpoint covers (want:bool) (base:nat) (rs:runs) q := match rs with [] => False | (k,w)::cs =>
  (k=want /\ base<=q<base+w) \/ covers want (base+w) cs q end.
Lemma covers_bounds want rs base q : covers want base rs q -> base <= q < ending base rs.
Proof.
  assert (E: forall cs b, b <= ending b cs) by
    (induction cs as [|[k w] cs IH]; intro b; cbn; [lia|specialize (IH (b+w)); lia]).
  revert base. induction rs as [|[k w] cs IH]; intros b; cbn; [tauto|].
  intros [[_ H]|H]; [specialize (E cs (b+w))|specialize (IH _ H)]; lia.
Qed.
Definition probe_with {T B R} (plus high : T -> T -> T) (lt : T -> T -> B) (both:B->B->B)
  (choose:B->T->R) (base off width:T) (matches:B) :=
  let candidate := high base off in choose (both matches (lt candidate (plus base width))) candidate.
Definition probe := probe_with Nat.add Nat.max Nat.ltb andb (fun b n => if b then Some n else None).
Fixpoint scan want off base (rs:runs) := match rs with [] => None | (k,w)::cs =>
  match probe base off w (Bool.eqb k want) with Some p => Some p | None => scan want off (base+w) cs end end.
Definition least (P:nat->Prop) (p:nat) := P p /\ forall q, P q -> p<=q.
Definition answer (P:nat->Prop) (r:option nat) := match r with Some p => least P p | None => forall q, ~P q end.
Lemma run_search want off base rs : answer (fun q => off<=q /\ covers want base rs q) (scan want off base rs).
Proof.
  revert base. induction rs as [|[k w] cs IH]; intro b; cbn [scan covers]; [unfold answer; tauto|].
  unfold probe,probe_with. destruct (Bool.eqb k want && (Nat.max b off <? b+w))%bool eqn:G.
  - apply andb_true_iff in G as [K R]. apply Bool.eqb_prop in K. apply Nat.ltb_lt in R.
    unfold answer,least. split; [split; [lia|left; split; [exact K|lia]]|].
    intros q [L [[_ InQ]|Later]]; [lia|apply covers_bounds in Later; lia].
  - assert (No: forall q, off<=q -> ~ (k=want /\ b<=q<b+w)).
    { intros q L [-> InQ]. rewrite Bool.eqb_reflx in G. cbn in G. apply Nat.ltb_ge in G; lia. }
    specialize (IH (b+w)). destruct (scan want off (b+w) cs); cbn [answer least] in *.
    + destruct IH as [[L InCs] Min]. split; [split; [exact L|now right]|].
      intros q [Lq [Here|There]]; [exfalso; exact (No q Lq Here)|apply Min; auto].
    + intros q [L [Here|There]]; [exact (No _ L Here)|apply (IH q); auto].
Qed.
(* EOF is a fallback result only for a hole search begun strictly before it. *)
Definition fallback {T} (want:bool) (eof:T) := if want then None else Some eof.
Definition seek want off rs := let eof := ending 0 rs in if off <? eof then
  match scan want off 0 rs with Some p => Some p | None => fallback want eof end else None.
Definition eligible want off rs q := off < ending 0 rs /\ off <= q /\
  (covers want 0 rs q \/ (want=false /\ q=ending 0 rs)).
Theorem seek_is_first want off rs : answer (eligible want off rs) (seek want off rs).
Proof.
  unfold eligible,seek. destruct (Nat.ltb_spec off (ending 0 rs)) as [Inside|Past]; [|cbn [answer]; intros q [Bad _]; lia].
  pose proof (run_search want off 0 rs) as H; destruct (scan want off 0 rs); cbn [answer least] in *.
  - destruct H as [[L Hit] Min]. split; [auto|]. intros q [_ [Lq [Here|[_ ->]]]];
    [apply Min; auto|apply covers_bounds in Hit; lia].
  - destruct want; cbn [fallback answer least].
    + intros q [_ [L [Here|[Bad _]]]]; [apply (H q); auto|discriminate].
    + split; [auto; lia|]. intros q [_ [L [Here|[_ ->]]]]; [exfalso; apply (H q); auto|lia].
Qed.
Corollary no_seek_at_eof want off rs : ending 0 rs <= off -> seek want off rs = None.
Proof. intro H. unfold seek; destruct (Nat.ltb_spec off (ending 0 rs)); [lia|reflexivity]. Qed.
Corollary no_match_exact want off rs : seek want off rs = None <-> forall q, ~eligible want off rs q.
Proof.
  pose proof (seek_is_first want off rs) as H; destruct (seek want off rs) as [p|]; cbn [answer least] in H.
  - split; [discriminate|intro All; exfalso; exact (All p (proj1 H))].
  - tauto.
Qed.
Corollary virtual_hole_exact off rs : seek false off rs = Some (ending 0 rs) <->
  off < ending 0 rs /\ forall q, off <= q -> ~ covers false 0 rs q.
Proof.
  pose proof (seek_is_first false off rs) as H; split.
  - intro E; rewrite E in H. destruct H as [[Inside _] First]. split; [exact Inside|].
    intros q L Here. assert (ending 0 rs <= q) by (apply First; unfold eligible; auto).
    apply covers_bounds in Here; lia.
  - intros [Inside No]. destruct (seek false off rs) as [p|]; cbn [answer least] in H.
    + destruct H as [[_ [L [Here|[_ E]]]] _]; [exfalso; exact (No _ L Here)|congruence].
    + exfalso; apply (H (ending 0 rs)); unfold eligible; auto; lia.
Qed.
