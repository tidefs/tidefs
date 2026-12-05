(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Require Import Rename RenameRust.

(* The wrapper's observable result, in addition to the staged directory.
   Publish (Some i) is a candidate for last-link checking, not an eviction. *)
Inductive outcome (I : Type) :=
| NotFound | AlreadyExists | NoChange | BadMap | Publish (candidate : option I).
Arguments NotFound {I}. Arguments AlreadyExists {I}. Arguments NoChange {I}.
Arguments BadMap {I}. Arguments Publish {I} _.
Definition expected {I} a (target : option I) : outcome I :=
  match a with Missing => NotFound | Exists => AlreadyExists | Keep => NoChange
  | Move => Publish target | Swap => Publish None end.

(* Minimal target language for edits to a PRIVATE directory clone. The Previous
   register is the old binding returned by the immediately preceding insert. *)
Inductive key := FromName | ToName.
Inductive value := SourceId | TargetId.
Inductive exit := Absent | Occupied | Unchanged | SubmitNone | SubmitPrevious.
Inductive code := Return (why : exit) | Erase (k : key) (next : code)
  | SetBinding (k : key) (v : value) (next : code).
Definition lower a := match a with
  | Missing => Return Absent | Exists => Return Occupied | Keep => Return Unchanged
  | Move => Erase FromName (SetBinding ToName SourceId (Return SubmitPrevious))
  | Swap => SetBinding FromName TargetId (SetBinding ToName SourceId (Return SubmitNone))
  end.

Section Concrete.
Context {Name Inode Map : Type}.
Variable same_name : forall x y : Name, {x=y}+{x<>y}.
Variable same_id : forall x y : Inode, {x=y}+{x<>y}.
Variable lookup : Map -> Name -> option Inode.
Variable erase : Map -> Name -> Map.
Variable insert : Map -> Name -> Inode -> Map * option Inode.
(* Explicit assumptions on the concrete map operations. No assumption about
   their internal layout or equality of concrete map representations. *)
Hypothesis erase_law : forall m k q,
  lookup (erase m k) q = put same_name (lookup m) k None q.
Hypothesis insert_law : forall m k v q,
  lookup (fst (insert m k v)) q = put same_name (lookup m) k (Some v) q.
Hypothesis displaced_law : forall m k v, snd (insert m k v) = lookup m k.

Variables src dst : Name.
Definition addr k := match k with FromName => src | ToName => dst end.
Fixpoint run (c : code) (m : Map) (s : Inode) (t previous : option Inode) : Map * outcome Inode :=
  match c with
  | Return why => (m, match why with Absent => NotFound | Occupied => AlreadyExists
      | Unchanged => NoChange | SubmitNone => Publish None | SubmitPrevious => Publish previous end)
  | Erase k next => run next (erase m (addr k)) s t previous
  | SetBinding k v next =>
      match (match v with SourceId => Some s | TargetId => t end) with
      | None => (m, BadMap)
      | Some i => let '(updated, old) := insert m (addr k) i in run next updated s t old
      end
  end.

Theorem edits_refine m s policy a : lookup m src = Some s ->
  allowed policy s (lookup m dst) a ->
  let result := run (lower a) m s (lookup m dst) None in
  snd result = expected a (lookup m dst) /\
  forall q, lookup (fst result) q = stage same_name a (lookup m) src dst q.
Proof.
  intros Hsrc Hlegal.
  destruct a; try (split; reflexivity).
  - assert (Hdiff : src <> dst).
    { intro H; subst dst; rewrite Hsrc in Hlegal. inversion Hlegal; congruence. }
    cbn [lower run addr].
    destruct (insert (erase m src) dst s) as [after old] eqn:E; cbn [fst snd].
    split.
    + pose proof (displaced_law (erase m src) dst s) as H.
      rewrite E in H; cbn in H. rewrite H, erase_law, put_elsewhere by congruence. reflexivity.
    + intro q. pose proof (insert_law (erase m src) dst s q) as H.
      rewrite E in H; cbn in H. rewrite H. cbn [stage]. rewrite Hsrc.
      unfold put; destruct (same_name q dst); [reflexivity|]. apply erase_law.
  - destruct (lookup m dst) as [t|] eqn:Ht; [|inversion Hlegal].
    cbn [lower run addr].
    destruct (insert m src t) as [middle prev] eqn:E1.
    destruct (insert middle dst s) as [after prev'] eqn:E2; split; [reflexivity|].
    intro q. cbn [fst]. pose proof (insert_law middle dst s q) as H2.
    pose proof (insert_law m src t q) as H1. rewrite E1 in H1; rewrite E2 in H2.
    cbn [fst] in H1,H2. rewrite H2. cbn [stage]. rewrite Hsrc,Ht.
    unfold put at 1 2. destruct (same_name q dst); [reflexivity|exact H1].
Qed.

(* Compose with the checked selector; neither src<>dst nor distinct inode
   IDs are caller obligations. No half-edited map is handed to publication. *)
Theorem compiled_rename_refines m s policy : lookup m src = Some s ->
  let a := eval same_id compiled policy s (lookup m dst) in
  let result := run (lower a) m s (lookup m dst) None in
  allowed policy s (lookup m dst) a /\
  snd result = expected a (lookup m dst) /\
  forall q, lookup (fst result) q = stage same_name a (lookup m) src dst q.
Proof.
  intro Hsrc; cbv zeta. split.
  - apply (proj2 (compiled_exact same_id _ _ _ _)); reflexivity.
  - apply edits_refine with (policy:=policy); [exact Hsrc|]. apply (proj2 (compiled_exact same_id _ _ _ _)); reflexivity.
Qed.
End Concrete.
