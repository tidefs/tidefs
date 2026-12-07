(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.
(* Committed lookups and ordered pending entries are independent inputs.
   No read-only operation can request replay, retirement or publication. *)
Section Recovery.
Context {Key Value Entry : Type}.
Record disk := Disk { committed : Key -> option Value; pending : list Entry }.
Inductive operation := Open | Read (key : Key) | Close.
Inductive result := Opened | Served (value : option Value) | Closed.
Definition step (d : disk) (mounted : bool) (op : operation) :=
  match mounted, op with
  | false, Open => Some (d,true,Opened)
  | true, Read k => Some (d,true,Served (committed d k))
  | true, Close => Some (d,false,Closed)
  | _, _ => None
  end.
Fixpoint run (d : disk) (m : bool) (ops : list operation) :=
  match ops with
  | [] => Some (d,m)
  | op :: rest => match step d m op with
    | Some (next,n,_) => run next n rest | None => None end
  end.
Theorem reads_committed d m k next n r : step d m (Read k) = Some (next,n,r) ->
  m = true /\ n = true /\ r = Served (committed d k).
Proof. destruct m; simpl; intros E; [inversion E;auto|discriminate]. Qed.
Theorem preserves_disk ops d m next n : run d m ops = Some (next,n) -> next=d.
Proof. revert m;induction ops as [|op rest IH];intro m;[simpl;congruence|].
 destruct m,op;simpl;try discriminate;apply IH. Qed.
Corollary preserves_ordered_entries ops d m next n : run d m ops = Some (next,n) ->
  committed next=committed d /\ pending next=pending d.
Proof. intro H;rewrite (preserves_disk ops d m next n H);auto. Qed.
End Recovery.
