
(** val fst : ('a1 * 'a2) -> 'a1 **)

let fst = function
| (x, _) -> x

(** val snd : ('a1 * 'a2) -> 'a2 **)

let snd = function
| (_, y) -> y



module Nat =
 struct
  (** val pred : int -> int **)

  let pred n0 =
    (fun fO fS n -> if n=0 then fO () else fS (n-1))
      (fun _ -> n0)
      (fun u0 -> u0)
      n0

  (** val add : int -> int -> int **)

  let rec add n0 m0 =
    (fun fO fS n -> if n=0 then fO () else fS (n-1))
      (fun _ -> m0)
      (fun p -> Stdlib.Int.succ (add p m0))
      n0

  (** val mul : int -> int -> int **)

  let rec mul n0 m0 =
    (fun fO fS n -> if n=0 then fO () else fS (n-1))
      (fun _ -> 0)
      (fun p -> add m0 (mul p m0))
      n0

  (** val pow : int -> int -> int **)

  let rec pow n0 m0 =
    (fun fO fS n -> if n=0 then fO () else fS (n-1))
      (fun _ -> Stdlib.Int.succ 0)
      (fun m1 -> mul n0 (pow n0 m1))
      m0
 end

(** val map : ('a1 -> 'a2) -> 'a1 list -> 'a2 list **)

let rec map f = function
| [] -> []
| a :: l1 -> (f a) :: (map f l1)

(** val seq : int -> int -> int list **)

let rec seq start len =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> [])
    (fun len0 -> start :: (seq (Stdlib.Int.succ start) len0))
    len

(** val in_dec : ('a1 -> 'a1 -> bool) -> 'a1 -> 'a1 list -> bool **)

let rec in_dec h a = function
| [] -> false
| a0 :: l1 -> let s = h a0 a in if s then true else in_dec h a l1

(** val remove : ('a1 -> 'a1 -> bool) -> 'a1 -> 'a1 list -> 'a1 list **)

let rec remove eq_dec x = function
| [] -> []
| y :: tl ->
  if eq_dec x y then remove eq_dec x tl else y :: (remove eq_dec x tl)

(** val filter : ('a1 -> bool) -> 'a1 list -> 'a1 list **)

let rec filter f = function
| [] -> []
| x :: l1 -> if f x then x :: (filter f l1) else filter f l1

type dir = (int * int) list

(** val lookup : int -> dir -> int option **)

let rec lookup k = function
| [] -> None
| p :: tl -> let (key, ino) = p in if (=) k key then Some ino else lookup k tl

(** val erase : int -> dir -> dir **)

let rec erase k = function
| [] -> []
| p :: tl ->
  let (key, ino) = p in if (=) k key then tl else (key, ino) :: (erase k tl)

type absent_op =
| StatMiss
| UnlinkMiss

type event =
| New of int * int
| ExistsAlready of int
| Found of int * int
| MissingName of absent_op * int
| Removed of int
| Unexpected

(** val advance : dir -> event -> (int * int) list option **)

let advance d = function
| New (k, i) ->
  (match lookup k d with
   | Some _ -> None
   | None -> if in_dec (=) i (map snd d) then None else Some ((k, i) :: d))
| ExistsAlready k -> (match lookup k d with
                      | Some _ -> Some d
                      | None -> None)
| Found (k, i) ->
  (match lookup k d with
   | Some j -> if (=) i j then Some d else None
   | None -> None)
| MissingName (_, k) ->
  (match lookup k d with
   | Some _ -> None
   | None -> Some d)
| Removed k ->
  (match lookup k d with
   | Some _ -> Some (erase k d)
   | None -> None)
| Unexpected -> None

type outcome =
| C
| E
| U
| M
| L
| N

(** val class0 : event -> outcome option **)

let class0 = function
| New (_, _) -> Some C
| ExistsAlready _ -> Some E
| Found (_, _) -> Some L
| MissingName (op0, _) ->
  (match op0 with
   | StatMiss -> Some N
   | UnlinkMiss -> Some M)
| Removed _ -> Some U
| Unexpected -> None

type counts = { c : int; e : int; u : int; m : int; l : int; n : int }

(** val zero : counts **)

let zero =
  { c = 0; e = 0; u = 0; m = 0; l = 0; n = 0 }

(** val bump : counts -> event -> counts **)

let bump s ev =
  let { c = a; e = b; u = d; m = f; l = g; n = h } = s in
  (match class0 ev with
   | Some o ->
     (match o with
      | C -> { c = (Stdlib.Int.succ a); e = b; u = d; m = f; l = g; n = h }
      | E -> { c = a; e = (Stdlib.Int.succ b); u = d; m = f; l = g; n = h }
      | U -> { c = a; e = b; u = (Stdlib.Int.succ d); m = f; l = g; n = h }
      | M -> { c = a; e = b; u = d; m = (Stdlib.Int.succ f); l = g; n = h }
      | L -> { c = a; e = b; u = d; m = f; l = (Stdlib.Int.succ g); n = h }
      | N -> { c = a; e = b; u = d; m = f; l = g; n = (Stdlib.Int.succ h) })
   | None -> s)

type op =
| Create
| Unlink
| Stat

type attempt = op * int

(** val observed : event -> attempt option **)

let observed = function
| New (k, _) -> Some (Create, k)
| ExistsAlready k -> Some (Create, k)
| Found (k, _) -> Some (Stat, k)
| MissingName (op0, k) ->
  (match op0 with
   | StatMiss -> Some (Stat, k)
   | UnlinkMiss -> Some (Unlink, k))
| Removed k -> Some (Unlink, k)
| Unexpected -> None

(** val eq_op : op -> op -> bool **)

let eq_op a b =
  match a with
  | Create -> (match b with
               | Create -> true
               | _ -> false)
  | Unlink -> (match b with
               | Unlink -> true
               | _ -> false)
  | Stat -> (match b with
             | Stat -> true
             | _ -> false)

(** val matches_attempt : attempt -> event -> bool **)

let matches_attempt a e0 =
  match observed e0 with
  | Some a0 -> let (o, k) = a0 in (&&) (eq_op (fst a) o) ((=) (snd a) k)
  | None -> false

type report =
| Plain of event
| CloseFailed of int * int

(** val valid_errno : int -> bool **)

let valid_errno n0 =
  (&&) ((<=) (Stdlib.Int.succ 0) n0)
    ((<=) n0
      (Nat.pred
        (Nat.pow (Stdlib.Int.succ (Stdlib.Int.succ 0)) (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0)))))))))))))))

(** val same_report : attempt -> report -> bool **)

let same_report a = function
| Plain e0 -> matches_attempt a e0
| CloseFailed (k, n0) ->
  (&&) ((&&) (valid_errno n0) (eq_op (fst a) Create)) ((=) (snd a) k)

(** val model_event : report -> event **)

let model_event = function
| Plain e0 -> e0
| CloseFailed (_, _) -> Unexpected

(** val mark_live : int list -> attempt -> int list **)

let mark_live live = function
| (o, k) ->
  (match o with
   | Create -> k :: (remove (=) k live)
   | Unlink -> remove (=) k live
   | Stat -> live)

(** val cleanup_targets : int list -> int list **)

let cleanup_targets live =
  filter (fun k -> if in_dec (=) k live then true else false)
    (seq (Stdlib.Int.succ 0) (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
      (Stdlib.Int.succ (Stdlib.Int.succ
      0)))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))
