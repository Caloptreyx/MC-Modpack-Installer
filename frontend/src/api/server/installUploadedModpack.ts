import { axiosInstance } from '@/api/axios.ts';
import { serializeForApi } from '@/lib/serialization/api-transform.ts';
import { type UploadInstallModpack, uploadInstallModpackSchema } from '../../lib/schemas.ts';
import { serverModpacksBase } from '../paths.ts';

export default async (serverUuid: string, data: UploadInstallModpack): Promise<void> => {
  await axiosInstance.post(
    `${serverModpacksBase(serverUuid)}/install`,
    serializeForApi(uploadInstallModpackSchema, data),
  );
};
