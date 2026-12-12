(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List.

(* One Pool name and its checked physical member. Parts of admission outside
   this model include the Linux exclusive device claim and exact selected root.
   [Some n] represents the registry's custody plus [n] mount reservations.
   A reservation covers creation, detached mounts and final superblock teardown.
   Import is installed only after the lower claim and root check both succeed. *)
Definition State := option nat.
Inductive Op := Import (admitted : bool) | Mount | Release | Export.

Definition step (s : State) (op : Op) : option State :=
  match s, op with
  | None, Import true => Some (Some 0)
  | Some n, Mount => Some (Some (S n))
  | Some (S n), Release => Some (Some n)
  | Some 0, Export => Some None
  | _, _ => None
  end.

Fixpoint run (s : State) (ops : list Op) : option State :=
  match ops with
  | nil => Some s
  | op :: tail => match step s op with None => None | Some s' => run s' tail end
  end.

Theorem no_mount_without_import : step None Mount = None.
Proof. reflexivity. Qed.

Theorem admission_failure_or_duplicate_never_acquires s n :
  step s (Import false) = None /\ step (Some n) (Import true) = None.
Proof. destruct s as [[|m]|], n; split; reflexivity. Qed.

Theorem export_never_releases_live_reservation n :
  step (Some (S n)) Export = None.
Proof. reflexivity. Qed.

Theorem releasing_mount_never_exports_pool n s :
  step (Some n) Release = Some s -> exists m, s = Some m.
Proof. destruct n; [discriminate |]. intros H; inversion H. now exists n. Qed.

Theorem custody_spans_unmounted_interval :
  run None (Import true :: Mount :: Release :: Mount :: Release :: nil) = Some (Some 0) /\
  run None (Import true :: Mount :: Release :: Mount :: Release :: Export :: nil) = Some None.
Proof. now split. Qed.

(* The custody states have no write action and the held interface is read-only. *)
Definition observes {Disk : Type} (disk : Disk) (s : State) ops :=
  option_map (fun next => (next, disk)) (run s ops).

Theorem admitted_readonly_trace_leaves_media_unchanged {Disk : Type} disk s ops next (disk' : Disk) :
  observes disk s ops = Some (next, disk') -> disk = disk'.
Proof. unfold observes. destruct (run s ops); [now inversion 1 | discriminate]. Qed.
