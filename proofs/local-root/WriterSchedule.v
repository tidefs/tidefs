(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool List PeanoNat.
Require Import RootPublication.
Import ListNotations.

Inductive effect := Write | Flush | Readback.
Definition one := [Write; Flush; Readback].
Definition on_copy (c : copy) := map (fun op => (c,op)) one.
Definition publication := on_copy Backup ++ on_copy Primary.

(* One already-admitted generation and four disjoint fixed sectors. A write
   may be torn even before it returns. A *successful* file-wide barrier makes
   all earlier completed writes stable. Reads, including successful ones, do
   not flush anything. The second component records a matching read AFTER a
   successful barrier, not merely a match in the page cache. *)
Inductive medium := Old | Pending | Stable.
Definition area := (medium * bool)%type.
Definition state := (area * area)%type. (* primary, backup *)
Definition initial : state := ((Old,false),(Old,false)).
Definition alter (s : state) c (f : area -> area) : state := match c with
| Primary => (f (fst s), snd s) | Backup => (fst s, f (snd s)) end.
Definition flushed (a : area) : area := match fst a with Pending => (Stable,false) | _ => a end.
Definition observed (a : area) : area := match fst a with Stable => (Stable,true) | _ => a end.
Definition success (s : state) (cmd : copy * effect) : state := match snd cmd with
| Write => alter s (fst cmd) (fun _ => (Pending,false))
| Flush => (flushed (fst s), flushed (snd s))
| Readback => alter s (fst cmd) observed end.
Definition uncertain (s : state) (cmd : copy * effect) := match snd cmd with
| Write => success s cmd | _ => s end.

(* A boundary can lose the client/worker before the next syscall. Inside a
   failed flush the old pending write might or might not have reached disk;
   each pending area gets its own nondeterministic survival outcome below.
   No effect after failure executes. A lost final reply is not Delivered. *)
Inductive stop := Boundary (n : nat) | InFlight (n : nat) | Delivered.
Definition prefix prog n := fold_left success (firstn n prog) initial.
Definition stopped prog t := match t with
| Delivered => fold_left success prog initial
| Boundary n => prefix prog n
| InFlight n => let s := prefix prog n in match nth_error prog n with
    | Some cmd => uncertain s cmd | None => s end end.
Definition survival (a : area) (o : outcome) := match fst a with
| Old => Unchanged | Pending => o | Stable => Whole end.
Definition image d g (s : state) po bo : disk := replace d (Nat.odd g) (fun c =>
  let o := match c with Primary => survival (fst s) po | Backup => survival (snd s) bo end in
  persist o (d (Nat.odd g) c) g).
Definition observed_cut t (s : state) po bo := match t with
| Delivered => Acknowledged | _ => match fst (fst s) with
    | Old => AtBackup (survival (snd s) bo) | _ => AtPrimary (survival (fst s) po) end end.
Definition floor_after (floor g : nat) t := match t with Delivered => g | _ => floor end.

(* Enumerate program counters, not storage outcomes or generation bounds.
   n >= 6 is the same completed prefix, with no possible next operation. *)
Ltac counters n := destruct n as [|[|[|[|[|[|[|n]]]]]]].
Definition durable_checked (a : area) := a = (Stable,true).
Theorem backup_before_primary t : let s := stopped publication t in
  fst (fst s) <> Old -> durable_checked (snd s).
Proof. destruct t as [n|n|]; try counters n; cbv; congruence. Qed.
Theorem reply_requires_both : let s := stopped publication Delivered in
  durable_checked (fst s) /\ durable_checked (snd s).
Proof. split; reflexivity. Qed.
Theorem writer_cut_refines d g t po bo : let s := stopped publication t in
  (forall p c, image d g s po bo p c = publish d g (observed_cut t s po bo) p c) /\
  (forall floor, floor_after floor g t = after_reply floor g (observed_cut t s po bo)).
Proof.
  destruct t as [n|n|]; try counters n.
  all: split; [intros p c; unfold image, publish, replace;
    destruct (Bool.eqb p (Nat.odd g)), c; reflexivity | reflexivity].
Qed.

Lemma select_extensional d e : (forall p c, d p c = e p c) -> select d = select e.
Proof. intro H; unfold select, candidate; now rewrite !H. Qed.
Corollary writer_cut_no_rollback d floor t po bo recovered :
  reachable d floor -> (highest d = 0 \/ mirrored d (highest d)) ->
  let g := S (highest d) in let s := stopped publication t in
  select (image d g s po bo) = Some recovered -> floor_after floor g t <= recovered.
Proof.
  intros R Ready g s Sel. destruct (writer_cut_refines d g t po bo) as [Media Reply].
  unfold s in Sel; rewrite (select_extensional _ _ Media) in Sel. rewrite Reply.
  eapply no_acknowledged_rollback; [eapply Rotate; eassumption | exact Sel].
Qed.

Definition at_copy (s : state) c := match c with Primary => fst s | Backup => snd s end.
Theorem repair_cut_refines d g dest t po bo : let s := stopped (on_copy dest) t in
  let o := survival (at_copy s dest) (match dest with Primary => po | Backup => bo end) in
  forall p c, image d g s po bo p c = repair d g dest o p c.
Proof. destruct dest,t as [n|n|]; try counters n; cbv zeta; intros p c;
  unfold image, repair, replace; destruct (Bool.eqb p (Nat.odd g)), c; reflexivity. Qed.
Corollary repair_schedule_keeps_selection d g dest t po bo :
  candidate (d (Nat.odd g)) = Some g -> d (Nat.odd g) (other dest) = Valid g ->
  select (image d g (stopped (on_copy dest) t) po bo) = select d.
Proof. intros. rewrite (select_extensional _ _ (repair_cut_refines d g dest t po bo));
  now apply interrupted_repair_preserves_selection. Qed.

Example failed_backup_flush_can_have_persisted :
  let t := InFlight 1 in observed_cut t (stopped publication t) Torn Whole = AtBackup Whole.
Proof. reflexivity. Qed.
Example both_stable_without_reply : let t := Boundary 6 in
  observed_cut t (stopped publication t) Torn Torn = AtPrimary Whole /\
  floor_after 4 5 t = 4.
Proof. split; reflexivity. Qed.
