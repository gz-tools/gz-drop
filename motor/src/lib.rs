//! Motor de transferencia de GZ Drop.
//!
//! Una sola conexión QUIC por envío:
//! - un stream bidireccional de control (manifiesto → respuesta → resumen final);
//! - N streams unidireccionales ("carriles") que llevan bloques de hasta 1 MiB.
//!
//! Cada bloque viaja con su hash BLAKE3, así que el receptor verifica según llega
//! y puede reanudar un envío cortado sabiendo qué bloques ya son buenos.
//! Los archivos pequeños van seguidos por el mismo carril, sin una petición por archivo.

pub mod descubrimiento;
pub mod disco;
pub mod emisor;
pub mod protocolo;
pub mod receptor;
pub mod tls;
