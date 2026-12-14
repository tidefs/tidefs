(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List Permutation.
Require Import EcFailureEnvelope DatasetProtection.
Import ListNotations.

(* One fixed target and topology. Each number identifies an exact dependency
   occurrence, including its binding, immutable version and physical evidence.
   Moving an edge to a different scope or changing evidence creates a new
   number. The seed enumeration contains every live occurrence at prepare. *)
Section Transition.
Variable cuts : list loss.
Variable placement : nat -> dependency.
Variable admitted : nat -> Prop. (* width, eligibility and exact validation *)
Definition next_view xs := View cuts (map placement xs).
Definition ready x := admitted x /\
  forall c, In c (by_members [] :: cuts) -> survives c (placement x) = true.
Definition tracked live pending := forall x, In x live -> ready x \/ In x pending.

(* Each step is a selected result. Unselected copies make no progress.
   Writes, replay and copy installs may remove arbitrary old occurrences,
   but only inherit unchanged ones or introduce qualified replacements. *)
Inductive progress : list nat -> list nat -> list nat -> Prop :=
  | start seed : progress seed seed seed
  | edit seed live pending changed :
      progress seed live pending ->
      (forall x, In x changed -> In x live \/ ready x) ->
      progress seed changed pending
  | advance seed live x tail :
      progress seed live (x :: tail) ->
      (In x live -> ready x) -> progress seed live tail.

Theorem no_untracked_debt seed live pending :
  progress seed live pending -> tracked live pending.
Proof.
  intro H. induction H as [s |s l p n _ IH E|s l x tl _ IH A];
    intros y Y; [now right| |].
  - destruct (E y Y); auto.
  - destruct (IH y Y) as [R|[<-|T]]; auto.
Qed.

Theorem activation seed live common retained :
  progress seed live [] -> live <> [] ->
  protected common (by_members [] :: cuts) = true ->
  jointly_covered common retained = true ->
  Forall admitted live /\ jointly_covered common (next_view live :: retained) = true.
Proof.
  intros P NE C Old.
  assert (All : forall x, In x live -> ready x).
  { intros x H. destruct (no_untracked_debt _ _ _ P x H) as [R|[]]; exact R. }
  split.
  - apply Forall_forall. intros x H. exact (proj1 (All x H)).
  - apply exact_shared_obligations. intros v [<-|V] cut L.
    + split.
      * unfold protected in C. rewrite forallb_forall in C. now apply C.
      * unfold complete. apply andb_true_iff. split.
        -- destruct live; [contradiction|reflexivity].
        -- apply forallb_forall. intros d H. apply in_map_iff in H as [x [<- X]].
           exact (proj2 (All x X) cut L).
    + exact (proj1 (exact_shared_obligations _ _) Old v V cut L).
Qed.
End Transition.

Print Assumptions no_untracked_debt.
Print Assumptions activation.

Module MoveOrder.

(* One verified copy costs a free slot at dest, then returns one at src.
   For a pinned copy or pure addition use a fresh sink as src. A sink
   never appears as a destination. Parallel edges keep their identities. *)
Record move := Move { occurrence : nat; src : nat; dest : nat }.
Definition counts (xs : list nat) := count_occ Nat.eq_dec xs.

Definition after (free : nat -> nat) m v :=
  (if Nat.eq_dec (src m) v then 1 else 0) +
  (free v - (if Nat.eq_dec (dest m) v then 1 else 0)).

(* There is a complete order, not necessarily the input order. *)
Inductive payable (free : nat -> nat) : list move -> Prop :=
| done : payable free []
| take m rest jobs : Permutation jobs (m :: rest) -> free (dest m) > 0 ->
    payable (after free m) rest -> payable free jobs.

Definition balance (free final : nat -> nat) jobs := forall v,
  free v + counts (map src jobs) v = final v + counts (map dest jobs) v.

(* Reserve one last departure of free space from each tight destination.
   It must lead strictly closer to a member with final space. *)
Definition exits (final rank : nat -> nat) jobs := forall v,
  In v (map dest jobs) -> final v = 0 ->
  exists m, In m jobs /\ dest m = v /\ rank (src m) < rank v.

Lemma counts_perm {A} (f : A -> nat) l r : Permutation l r ->
  forall v, counts (map f l) v = counts (map f r) v.
Proof.
  intro P. apply (proj1 (Permutation_count_occ Nat.eq_dec _ _)).
  now apply Permutation_map.
Qed.

Lemma step free final jobs m rest : Permutation jobs (m :: rest) ->
  free (dest m) > 0 -> (balance free final jobs <-> balance (after free m) final rest).
Proof.
  intros P F. unfold balance, after. split; intros H v; specialize (H v);
    rewrite (counts_perm src _ _ P v), (counts_perm dest _ _ P v) in *;
    unfold counts in *; cbn [map count_occ] in *;
    destruct (Nat.eq_dec (src m) v), (Nat.eq_dec (dest m) v) as [E|];
    try rewrite E in F; lia.
Qed.

(* In reverse execution order, give the last move into a tight member a
   higher rank than its source. No later move can return space there. *)
Lemma needed free jobs : payable free jobs ->
  exists final rank, balance free final jobs /\ exits final rank jobs.
Proof.
  intro P. induction P as [free|free m rest jobs P F _ [final [rank [B X]]]].
  - exists free, (fun _ => 0). split; [intro; reflexivity|intros v []].
  - exists final. apply (proj2 (step free final jobs m rest P F)) in B as B'.
    assert (cases : (In (dest m) (map dest rest) \/ final (dest m) <> 0) \/
        (~ In (dest m) (map dest rest) /\ final (dest m) = 0)).
    { destruct (in_dec Nat.eq_dec (dest m) (map dest rest)),
        (Nat.eq_dec (final (dest m)) 0); tauto. }
    destruct cases as [later|[last tight]].
    + exists rank. split; [exact B'|]. intros v V Z.
      apply (Permutation_in _ (Permutation_map dest P)) in V.
      assert (D : In v (map dest rest)) by (destruct V as [<-|D]; tauto).
      destruct (X v D Z) as [e [I K]]. exists e. split; [|exact K].
      apply (Permutation_in _ (Permutation_sym P)). now right.
    + assert (unused : ~ In (dest m) (map src (m :: rest))).
      { intro I. apply (count_occ_In Nat.eq_dec) in I.
        rewrite (count_occ_In Nat.eq_dec) in last. specialize (B (dest m)).
        unfold after, counts in B. cbn [map count_occ] in I.
        destruct (Nat.eq_dec (src m) (dest m)); lia. }
      exists (fun v => if Nat.eq_dec (dest m) v then S (rank (src m)) else rank v).
      split; [exact B'|]. intros v V Z.
      apply (Permutation_in _ (Permutation_map dest P)) in V.
      destruct (Nat.eq_dec (dest m) v) as [<-|N].
      * exists m. split.
        -- apply (Permutation_in _ (Permutation_sym P)). now left.
        -- split; [reflexivity|]. destruct (Nat.eq_dec (dest m) (src m));
             [exfalso; apply unused; now left|lia].
      * destruct V as [E|D]; [contradiction|].
        destruct (X _ D Z) as [e [I [E L]]]. exists e. split.
        -- apply (Permutation_in _ (Permutation_sym P)). now right.
        -- split; [assumption|]. destruct (Nat.eq_dec (dest m) (src e)) as [Eq|]; [|assumption].
           exfalso. apply unused. right. rewrite Eq. now apply in_map.
Qed.

Lemma equal_load l r : length l = length r ->
  (forall v, counts l v <= counts r v) -> Permutation l r.
Proof.
  revert r. induction l as [|a l IH]; intros r L H.
  - destruct r; [reflexivity|discriminate].
  - assert (I : In a r).
    { apply (count_occ_In Nat.eq_dec). specialize (H a). unfold counts in H.
      rewrite count_occ_cons_eq in H by reflexivity. lia. }
    apply in_split in I as [p [q ->]].
    eapply Permutation_trans; [|apply Permutation_middle]. constructor. apply IH.
    + rewrite !length_app in *. simpl in *. lia.
    + intro v. specialize (H v). unfold counts in *. rewrite count_occ_app in *.
      cbn [count_occ] in H. destruct (Nat.eq_dec a v); lia.
Qed.

(* If all demand were blocked, every remaining target would have to be
   tight and every source a target. Following exits would descend forever. *)
Lemma enabled free final rank jobs : jobs <> [] -> balance free final jobs ->
  exits final rank jobs -> exists m, In m jobs /\ free (dest m) > 0.
Proof.
  intros NE B X. destruct (Exists_dec (fun m => free (dest m) > 0) jobs) as [E|N].
  - intro m. destruct (free (dest m)); [right|left]; lia.
  - now apply Exists_exists.
  - exfalso. rewrite Exists_exists in N.
    assert (blocked : forall v, In v (map dest jobs) -> free v = 0).
    { intros v V. apply in_map_iff in V as [m [<- I]].
      destruct (free (dest m)) eqn:E; [reflexivity|]. exfalso.
      apply N. exists m. split; [assumption|lia]. }
    assert (P : Permutation (map dest jobs) (map src jobs)).
    { apply equal_load; [now rewrite !length_map|]. intro v. specialize (B v).
      destruct (in_dec Nat.eq_dec v (map dest jobs)) as [D|D].
      - specialize (blocked v D). lia.
      - rewrite (count_occ_In Nat.eq_dec) in D. unfold counts. lia. }
    assert (none : forall n v, rank v < n -> ~ In v (map dest jobs)).
    { induction n as [|n IH]; intros v L V; [lia|].
      specialize (blocked v V). specialize (B v).
      pose proof (proj1 (Permutation_count_occ Nat.eq_dec _ _) P v) as C.
      unfold counts in B. assert (Z : final v = 0) by lia.
      destruct (X v V Z) as [m [I [_ R]]]. apply (IH (src m)); [lia|].
      apply (Permutation_in _ (Permutation_sym P)). now apply in_map. }
    destruct jobs as [|m rest]; [contradiction|].
    apply (none (S (rank (dest m))) (dest m)); [lia|now left].
Qed.

(* Take non-descending moves into this destination first. The last exit
   is still present whenever another move needs the same destination. *)
Definition first (rank : nat -> nat) jobs m :=
  rank (dest m) <= rank (src m) \/
  forall e, In e jobs -> dest e = dest m -> rank (src e) < rank (dest m).

Lemma pick rank jobs v : In v (map dest jobs) ->
  exists m, In m jobs /\ dest m = v /\ first rank jobs m.
Proof.
  intro I. destruct (Exists_dec (fun m => dest m = v /\ rank v <= rank (src m)) jobs) as [E|N].
  - intro m. destruct (Nat.eq_dec (dest m) v), (Nat.leb_spec0 (rank v) (rank (src m)));
      [left|right|right|right]; tauto.
  - apply Exists_exists in E as [m [M [<- L]]]. exists m. unfold first. auto.
  - apply in_map_iff in I as [m [D M]]. exists m. split; [assumption|].
    split; [assumption|]. unfold first. rewrite D. right. intros e J A. rewrite Exists_exists in N.
    destruct (Nat.leb_spec0 (rank v) (rank (src e))); [exfalso; apply N; exists e; auto|lia].
Qed.

(* Every permitted choice preserves the same ranks, even when a different
   worker gets the next available destination. Debit before credit. *)
Lemma preserve free final rank jobs m rest : balance free final jobs ->
  exits final rank jobs -> Permutation jobs (m :: rest) ->
  free (dest m) > 0 -> first rank jobs m ->
  balance (after free m) final rest /\ exits final rank rest.
Proof.
  intros B X P F choice. split; [now apply (proj1 (step free final jobs m _ P F))|].
  intros v V Z. assert (U : forall e, In e rest -> In e jobs).
  { intros e I. apply (Permutation_in _ (Permutation_sym P)). now right. }
  apply in_map_iff in V as [e [<- E]].
  destruct (X _ (in_map dest jobs e (U e E)) Z) as [w [W [K R]]].
  apply (Permutation_in _ P) in W as [<-|W].
  - exists e. split; [assumption|]. split; [reflexivity|].
    rewrite <- K in R. destruct choice as [L|all]; [lia|].
    rewrite <- K. apply all; auto.
  - exists w. auto.
Qed.

Theorem exact free jobs : payable free jobs <->
  exists final rank, balance free final jobs /\ exits final rank jobs.
Proof.
  split; [apply needed|]. intros [final [rank [B X]]].
  remember (length jobs) as n eqn:L. revert jobs free L B X.
  induction n as [|n IH]; intros jobs free L B X.
  - destruct jobs; [constructor|discriminate].
  - destruct (enabled free final rank jobs ltac:(intros ->; discriminate) B X)
      as [a [A F]].
    destruct (pick rank jobs (dest a) (in_map dest jobs a A)) as [m [M [D choice]]].
    apply in_split in M as [p [q J]].
    assert (P : Permutation jobs (m :: p ++ q)) by (rewrite J; symmetry; apply Permutation_middle).
    rewrite <- D in F. eapply take; [exact P|exact F|].
    destruct (preserve free final rank jobs m _ B X P F choice) as [C Y].
    apply IH; [pose proof (Permutation_length P); simpl in *; lia|exact C|exact Y].
Qed.

Print Assumptions preserve.
Print Assumptions exact.
End MoveOrder.
